import logging
import os
import struct
import sys
from pathlib import Path

import av
import numpy as np

from .formatting import dictionary_entries, format_transcript

LOG = logging.getLogger(__name__)
SAMPLE_RATE = 16_000
# Media the long-form page may import. Everything is normalized to a 16-bit mono WAV for Whisper and history.
MEDIA_SUFFIXES = {".wav", ".mp3", ".m4a", ".flac", ".ogg", ".opus", ".mp4", ".mkv", ".webm", ".mov"}

os.environ["HF_HUB_DISABLE_TELEMETRY"] = "1"
os.environ["HF_HUB_DISABLE_IMPLICIT_TOKEN"] = "1"
os.environ.setdefault("HF_HUB_DISABLE_SYMLINKS_WARNING", "1")


class Transcriber:
    def __init__(self, cache):
        self.cache = cache
        self.model = None
        self.settings_key = None
        self.device = None
        self.precision = None
        self.dll_paths = []
        self.checked_cuda_paths = False

    def _cuda_available(self):
        if not self.checked_cuda_paths and sys.platform == "win32":
            # A PyInstaller build keeps the NVIDIA wheels' DLLs under its bundle folder.
            frozen = getattr(sys, "_MEIPASS", None)
            packages = Path(frozen) / "nvidia" if frozen else Path(sys.prefix) / "Lib" / "site-packages" / "nvidia"
            directories = [path for path in packages.glob("*/bin") if path.is_dir()]
            self.dll_paths = [os.add_dll_directory(str(path)) for path in directories]
            os.environ["PATH"] = os.pathsep.join([*(str(path) for path in directories), os.environ.get("PATH", "")])
            self.checked_cuda_paths = True
        elif not self.checked_cuda_paths:
            # On Linux the NVIDIA wheels' libraries aren't on the loader path, so load them up front.
            import ctypes
            import sysconfig

            packages = Path(sysconfig.get_paths()["purelib"]) / "nvidia"
            pending = sorted(packages.glob("*/lib/lib*.so*"))
            # Libraries depend on each other, so retry until a pass loads nothing new.
            while pending:
                failed = []
                for library in pending:
                    try:
                        self.dll_paths.append(ctypes.CDLL(str(library), mode=ctypes.RTLD_GLOBAL))
                    except OSError:
                        failed.append(library)
                if len(failed) == len(pending):
                    LOG.debug("Could not preload %s", ", ".join(path.name for path in failed))
                    break
                pending = failed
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
        self.precision = None
        model_path = self.cache / model_name
        required = ["config.json", "model.bin", "tokenizer.json"]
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
                    self.precision = "float16"
            except (RuntimeError, OSError, ValueError):
                LOG.exception("NVIDIA backend could not load. Using CPU.")
                self.model = None

        if self.model is None:
            self._load_cpu(model_path)
        self.settings_key = key
        return self.device

    def _load_cpu(self, model_path):
        from faster_whisper import WhisperModel

        threads = min(8, os.cpu_count() or 4)
        self.model = WhisperModel(str(model_path), device="cpu", compute_type="int8",
                                  local_files_only=True, cpu_threads=threads)
        self.device = "CPU"
        self.precision = f"int8, {threads} threads"

    def recognize(self, samples, quiet, hotwords, canceled):
        from faster_whisper.vad import VadOptions, get_speech_timestamps

        # Whispered speech scores lower in Silero VAD, so quiet chunks accept weaker speech.
        vad = VadOptions(threshold=0.3 if quiet else 0.5, min_silence_duration_ms=550, speech_pad_ms=350)

        def decode(audio, offset, prompt):
            segments, _ = self.model.transcribe(
                audio, language="en", beam_size=5, hotwords=prompt,
                vad_filter=True, vad_parameters=vad, condition_on_previous_text=False,
            )
            pieces = []
            for segment in segments:
                if canceled.is_set():
                    break
                pieces.append((offset + segment.start, offset + segment.end, segment.text.strip()))
            return pieces

        pieces = decode(samples, 0.0, hotwords)
        if hotwords and not canceled.is_set():
            # Vocabulary hints occasionally make Whisper end a window early and skip the speech after it.
            # Decode any skipped speech again without the hints.
            speech = get_speech_timestamps(samples, vad)
            for start, end in missed_speech(speech, pieces, len(samples)):
                if canceled.is_set():
                    break
                found = decode(samples[start:end], start / SAMPLE_RATE, None)
                LOG.info("Recovered %.1f s of skipped speech.", (end - start) / SAMPLE_RATE)
                pieces.extend(found)
            pieces.sort()
        return " ".join(text for _, _, text in pieces if text)

    def transcribe(self, recording, settings, canceled, on_progress=None):
        self.load(settings.model, settings.device)
        terms = dict.fromkeys(correct for _, correct in dictionary_entries(settings.vocabulary))
        hotwords = ", ".join(terms)[:500] or None
        chunks = []
        total_seconds = recording.frames / max(recording.sample_rate, 1)
        longform = getattr(settings, "mode", "dictation") == "longform"
        if on_progress and total_seconds > 0:
            on_progress(0.0, total_seconds)
        for samples, done_seconds in audio_chunks(recording):
            if canceled.is_set():
                return "", self.device
            samples, quiet = clean_audio(samples, settings)

            try:
                words = self.recognize(samples, quiet, hotwords, canceled)
            except (RuntimeError, OSError):
                if self.device != "NVIDIA GPU":
                    raise
                LOG.exception("NVIDIA transcription failed. Retrying on CPU.")
                self.model = None
                self.settings_key = None
                self._load_cpu(self.cache / settings.model)
                self.settings_key = (settings.model, settings.device)
                words = self.recognize(samples, quiet, hotwords, canceled)
            if words:
                chunks.append(words)
            if on_progress and total_seconds > 0:
                on_progress(min(total_seconds, done_seconds), total_seconds)
        if canceled.is_set():
            return "", self.device
        joiner = "\n\n" if longform else " "
        return format_transcript(joiner.join(chunks), settings), self.device


def normalize_to_wav(source, destination):
    """Copy or convert `source` into a 16-bit mono PCM WAV at `destination` for Whisper and history."""
    source = Path(source)
    destination = Path(destination)
    suffix = source.suffix.casefold()
    if suffix not in MEDIA_SUFFIXES:
        raise ValueError(f"Unsupported media type: {source.suffix or '(none)'}")
    if not source.is_file():
        raise ValueError("The selected file could not be found.")
    destination.parent.mkdir(parents=True, exist_ok=True)
    if suffix == ".wav" and _is_pcm_mono_wav(source):
        if source.resolve() != destination.resolve():
            destination.write_bytes(source.read_bytes())
        return
    _decode_to_wav(source, destination)


def _is_pcm_mono_wav(path):
    with path.open("rb") as stream:
        head = stream.read(12)
        if head[:4] != b"RIFF" or head[8:12] != b"WAVE":
            return False
        while True:
            chunk = stream.read(8)
            if len(chunk) < 8:
                return False
            name, size = struct.unpack("<4sI", chunk)
            if name == b"fmt ":
                body = stream.read(size + (size & 1))
                audio_format, channels, _, _, _, bits = struct.unpack("<HHIIHH", body[:16])
                return (audio_format, channels, bits) == (1, 1, 16)
            stream.seek(size + (size & 1), os.SEEK_CUR)


def _decode_to_wav(source, destination):
    temporary = destination.with_suffix(destination.suffix + ".tmp")
    try:
        with av.open(str(source)) as container:
            stream = next((item for item in container.streams if item.type == "audio"), None)
            if stream is None:
                raise ValueError("The selected file has no audio track.")
            resampler = av.AudioResampler(format="s16", layout="mono", rate=stream.rate or SAMPLE_RATE)
            rate = resampler.rate
            frames = 0
            with temporary.open("wb") as out:
                out.write(b"\0" * 44)
                for packet in container.demux(stream):
                    for frame in packet.decode():
                        for converted in resampler.resample(frame):
                            samples = converted.to_ndarray().ravel()
                            out.write(samples.astype("<i2").tobytes())
                            frames += len(samples)
                for converted in resampler.resample(None):
                    samples = converted.to_ndarray().ravel()
                    out.write(samples.astype("<i2").tobytes())
                    frames += len(samples)
                if frames == 0:
                    raise ValueError("The selected file has no audio samples.")
                size = frames * 2
                out.seek(0)
                out.write(_wav_header(rate, size))
        temporary.replace(destination)
    except Exception:
        temporary.unlink(missing_ok=True)
        raise


def _wav_header(sample_rate, size):
    return struct.pack(
        "<4sI4s4sIHHIIHH4sI",
        b"RIFF", 36 + size, b"WAVE", b"fmt ", 16,
        1, 1, sample_rate, sample_rate * 2, 2, 16,
        b"data", size,
    )


def missed_speech(speech, pieces, length, minimum=1.0, margin=0.25, padding=0.2):
    """Return sample ranges of detected speech that no transcribed segment covers.

    Segment timestamps are approximate, so covered spans are widened by a margin and only gaps
    longer than the minimum count as missed speech.
    """
    covered = [(start - margin, end + margin) for start, end, _ in pieces]
    missed = []
    for region in speech:
        start, end = region["start"] / SAMPLE_RATE, region["end"] / SAMPLE_RATE
        gaps = [(start, end)]
        for low, high in covered:
            gaps = [part for gap_start, gap_end in gaps
                    for part in ((gap_start, min(gap_end, low)), (max(gap_start, high), gap_end))
                    if part[1] > part[0]]
        missed.extend(gap for gap in gaps if gap[1] - gap[0] >= minimum)
    return [(max(0, int((start - padding) * SAMPLE_RATE)), min(length, int((end + padding) * SAMPLE_RATE)))
            for start, end in missed]


TARGET_LEVEL_DB = -20.0
# Speech averaging below this level is treated as whispering or a distant microphone.
QUIET_SPEECH_DB = -36.0


def clean_audio(samples, settings):
    """Prepare one chunk for Whisper: repair clipping (Base), remove rumble, level quiet speech, then denoise.

    Returns the samples and whether the chunk held quiet (likely whispered) speech.
    """
    quiet = False
    if not len(samples):
        return samples, quiet
    if settings.model == "base":
        # Small already copes with clipped speech; Base misreads it, so only Base pays for the repair.
        samples = declip(samples)
    samples = samples - np.mean(samples)
    samples = run_filter(samples, "highpass", "f=80:poles=2")
    if settings.auto_gain:
        samples, quiet = automatic_gain(samples)
    if settings.noise_reduction:
        samples = reduce_noise(samples)
    return soft_limit(samples), quiet


def declip(samples):
    """Rebuild waveform peaks flattened by an overloaded microphone. Unclipped audio is returned unchanged."""
    peak = float(np.max(np.abs(samples)))
    # Natural speech touches its peak only a few times; clipped audio sits on it for many samples.
    if peak < 0.05 or np.count_nonzero(np.abs(samples) >= peak * 0.999) < max(20, len(samples) // 2000):
        return samples
    # 50% window overlap halves the default cost and recognized clipped speech at least as well.
    return run_filter(samples, "adeclip", "o=50")[:len(samples)]


def automatic_gain(samples):
    """Raise quiet speech toward a steady level without lifting silence above a noise ceiling.

    Whispering is detected from the speech level and gets a stronger boost.
    """
    frame = SAMPLE_RATE // 50
    count = len(samples) // frame
    if count < 10:
        return samples, False
    power = np.mean(samples[:count * frame].reshape(count, frame).astype(np.float64) ** 2, axis=1) + 1e-12
    level = 10 * np.log10(power)
    floor = float(np.percentile(level, 10))
    # Look for speech with the more sensitive whisper margin first, then classify it.
    speech = level > max(floor + 4.0, -75.0)
    if not speech.any():
        return samples, False
    quiet = 10 * np.log10(np.mean(power[speech])) < QUIET_SPEECH_DB
    if not quiet:
        speech = level > max(floor + 6.0, -75.0)
        if not speech.any():
            return samples, False
    max_gain_db, noise_ceiling_db = (32.0, -38.0) if quiet else (18.0, -48.0)

    # Follow the speech level over about 1.5 seconds so the gain tracks the voice, not each syllable.
    window = np.ones(min(75, count))  # "same" convolution returns the longer length, so never exceed count
    speech_frames = np.convolve(speech.astype(np.float64), window, "same")
    speech_power = np.convolve(power * speech, window, "same")
    overall = 10 * np.log10(np.mean(power[speech]))
    local = np.full(count, overall)
    tracked = speech_frames >= 5
    local[tracked] = 10 * np.log10(np.maximum(speech_power[tracked], 1e-12) / speech_frames[tracked])
    gain_db = np.clip(TARGET_LEVEL_DB - local, 0.0, max_gain_db)
    gain_db = np.minimum(gain_db, max(0.0, noise_ceiling_db - floor))
    gain_db = np.convolve(np.pad(gain_db, 12, mode="edge"), np.ones(25) / 25, "valid")

    centers = np.arange(count) * frame + frame / 2
    gain = np.interp(np.arange(len(samples)), centers, 10 ** (gain_db / 20))
    return (samples * gain).astype(np.float32), quiet


def soft_limit(samples, threshold=0.9):
    """Round off peaks above the threshold instead of hard clipping them."""
    samples = np.array(samples, dtype=np.float32)
    magnitude = np.abs(samples)
    loud = magnitude > threshold
    if loud.any():
        headroom = 1.0 - threshold
        samples[loud] = np.sign(samples[loud]) * (threshold + headroom * np.tanh((magnitude[loud] - threshold) / headroom))
    return samples


def reduce_noise(samples):
    # afftdn delays the audio by 25 ms. Pad the end so the final samples can clear the filter.
    delay = SAMPLE_RATE // 40
    return run_filter(np.pad(samples, (0, delay)), "afftdn", "nr=10:nf=-40:gs=3:tn=1")[delay:]


def run_filter(samples, name, arguments):
    frame = av.AudioFrame.from_ndarray(np.ascontiguousarray(samples, dtype=np.float32).reshape(1, -1),
                                       format="fltp", layout="mono")
    frame.sample_rate = SAMPLE_RATE

    graph = av.filter.Graph()
    source = graph.add_abuffer(sample_rate=SAMPLE_RATE, format="fltp", layout="mono")
    audio_filter = graph.add(name, arguments)
    sink = graph.add("abuffersink")
    graph.link_nodes(source, audio_filter, sink)
    graph.configure()
    graph.push(frame)
    graph.push(None)

    filtered = []
    while True:
        try:
            filtered.append(graph.pull().to_ndarray().ravel())
        except av.error.EOFError:
            break
    return np.concatenate(filtered) if filtered else np.zeros(0, np.float32)


def audio_chunks(recording):
    rate = recording.sample_rate
    frames_available = recording.frames
    done_frames = 0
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
        done_frames += len(samples)
        done_seconds = done_frames / max(rate, 1)
        if rate != SAMPLE_RATE:
            resampler = av.AudioResampler(format="fltp", layout="mono", rate=SAMPLE_RATE)
            frame = av.AudioFrame.from_ndarray(samples.reshape(1, -1), format="s16", layout="mono")
            frame.sample_rate = rate
            frames = [*resampler.resample(frame), *resampler.resample(None)]
            if frames:
                yield np.concatenate([item.to_ndarray().ravel() for item in frames]), done_seconds
        else:
            yield samples.astype(np.float32) / 32768.0, done_seconds
