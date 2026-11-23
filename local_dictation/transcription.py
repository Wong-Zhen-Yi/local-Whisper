import logging
import os
import sys
from pathlib import Path

import av
import numpy as np

from .formatting import dictionary_entries, format_transcript

LOG = logging.getLogger(__name__)
SAMPLE_RATE = 16_000

os.environ["HF_HUB_DISABLE_TELEMETRY"] = "1"
os.environ["HF_HUB_DISABLE_IMPLICIT_TOKEN"] = "1"
os.environ.setdefault("HF_HUB_DISABLE_SYMLINKS_WARNING", "1")


class Transcriber:
    def __init__(self, cache):
        self.cache = cache
        self.model = None
        self.settings_key = None
        self.device = None
        self.dll_paths = []
        self.checked_cuda_paths = False

    def _cuda_available(self):
        if not self.checked_cuda_paths:
            packages = Path(sys.prefix) / "Lib" / "site-packages" / "nvidia"
            directories = [path for path in packages.glob("*/bin") if path.is_dir()]
            self.dll_paths = [os.add_dll_directory(str(path)) for path in directories]
            os.environ["PATH"] = os.pathsep.join([*(str(path) for path in directories), os.environ.get("PATH", "")])
            self.checked_cuda_paths = True
        import ctranslate2

        return ctranslate2.get_cuda_device_count() > 0

    def load(self, model_name, preference):
        from faster_whisper import WhisperModel, download_model

        key = (model_name, preference)
        if self.model is not None and self.settings_key == key:
            return self.device

        self.model = None
        self.settings_key = None
        self.device = None
        model_path = self.cache / model_name
        required = ["config.json", "model.bin", "tokenizer.json"]
        if model_name == "turbo":
            required.append("preprocessor_config.json")
        if not all((model_path / filename).is_file() for filename in required) or not (
            (model_path / "vocabulary.txt").is_file() or (model_path / "vocabulary.json").is_file()
        ):
            download_model(model_name, output_dir=str(model_path))

        if preference == "auto":
            try:
                if self._cuda_available():
                    self.model = WhisperModel(str(model_path), device="cuda", compute_type="float16",
                                              local_files_only=True)
                    segments, _ = self.model.transcribe(np.zeros(SAMPLE_RATE, np.float32), language="en",
                                                        beam_size=1, max_new_tokens=2, without_timestamps=True)
                    tuple(segments)
                    self.device = "NVIDIA GPU"
            except (RuntimeError, OSError, ValueError):
                LOG.exception("NVIDIA backend could not load. Using CPU.")
                self.model = None

        if self.model is None:
            self._load_cpu(model_path)
        self.settings_key = key
        return self.device

    def _load_cpu(self, model_path):
        from faster_whisper import WhisperModel

        self.model = WhisperModel(str(model_path), device="cpu", compute_type="int8",
                                  local_files_only=True, cpu_threads=min(8, os.cpu_count() or 4))
        self.device = "CPU"

    def transcribe(self, recording, settings, canceled):
        from faster_whisper.vad import VadOptions

        self.load(settings.model, settings.device)
        terms = dict.fromkeys(correct for _, correct in dictionary_entries(settings.vocabulary))
        hotwords = ", ".join(terms)[:500] or None
        vad = VadOptions(min_silence_duration_ms=550, speech_pad_ms=350)

        def recognize(samples):
            segments, _ = self.model.transcribe(
                samples, language="en", beam_size=3, hotwords=hotwords, vad_filter=True,
                vad_parameters=vad, condition_on_previous_text=False,
            )
            words = []
            for segment in segments:
                if canceled.is_set():
                    break
                words.append(segment.text.strip())
            return " ".join(words)

        chunks = []
        for samples in audio_chunks(recording):
            if canceled.is_set():
                return "", self.device
            if settings.noise_reduction:
                samples = reduce_noise(samples)

            try:
                words = recognize(samples)
            except (RuntimeError, OSError):
                if self.device != "NVIDIA GPU":
                    raise
                LOG.exception("NVIDIA transcription failed. Retrying on CPU.")
                self.model = None
                self.settings_key = None
                self._load_cpu(self.cache / settings.model)
                self.settings_key = (settings.model, settings.device)
                words = recognize(samples)
            if words:
                chunks.append(words)
        if canceled.is_set():
            return "", self.device
        return format_transcript(" ".join(chunks), settings), self.device


def reduce_noise(samples):
    # afftdn delays the audio by 25 ms. Pad the end so the final samples can clear the filter.
    delay = SAMPLE_RATE // 40
    padded = np.pad(samples, (0, delay))
    frame = av.AudioFrame.from_ndarray(padded.reshape(1, -1), format="fltp", layout="mono")
    frame.sample_rate = SAMPLE_RATE

    graph = av.filter.Graph()
    source = graph.add_abuffer(sample_rate=SAMPLE_RATE, format="fltp", layout="mono")
    denoiser = graph.add("afftdn", "nr=10:nf=-40:gs=3")
    sink = graph.add("abuffersink")
    graph.link_nodes(source, denoiser, sink)
    graph.configure()
    graph.push(frame)
    graph.push(None)

    filtered = []
    while True:
        try:
            filtered.append(graph.pull().to_ndarray().ravel())
        except av.error.EOFError:
            break
    return np.concatenate(filtered)[delay:]


def audio_chunks(recording):
    rate = recording.sample_rate
    frames_available = recording.frames
    while frames_available:
        read_frames = min(frames_available, rate * 60)
        audio = recording.stream.read(read_frames * 2)
        samples = np.frombuffer(audio, dtype=np.int16)
        if len(samples) != read_frames:
            raise OSError("The local recording ended unexpectedly.")

        if frames_available > read_frames:
            # Split in the quietest 40 ms toward the end of the chunk.
            window = rate // 25
            tail_start = read_frames - window * 125
            tail = samples[tail_start:tail_start + window * 125].reshape(125, window).astype(np.float32)
            split = tail_start + window * int(np.argmin(np.mean(tail ** 2, axis=1))) + window // 2
            recording.stream.seek((split - read_frames) * 2, os.SEEK_CUR)
            samples = samples[:split]

        frames_available -= len(samples)
        if rate != SAMPLE_RATE:
            resampler = av.AudioResampler(format="fltp", layout="mono", rate=SAMPLE_RATE)
            frame = av.AudioFrame.from_ndarray(samples.reshape(1, -1), format="s16", layout="mono")
            frame.sample_rate = rate
            frames = [*resampler.resample(frame), *resampler.resample(None)]
            if frames:
                yield np.concatenate([item.to_ndarray().ravel() for item in frames])
        else:
            yield samples.astype(np.float32) / 32768.0
