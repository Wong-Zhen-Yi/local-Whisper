import ctypes
import queue
import tempfile
import threading
from collections import Counter
from dataclasses import dataclass
from typing import BinaryIO

import numpy as np
import sounddevice as sd


def microphones():
    hosts = sd.query_hostapis()
    devices = sd.query_devices()
    wasapi = next((index for index, host in enumerate(hosts) if "WASAPI" in host["name"]), None)
    inputs = [(index, item["name"]) for index, item in enumerate(devices) if item["max_input_channels"]]
    preferred = [(index, name) for index, name in inputs if devices[index]["hostapi"] == wasapi]
    selected = preferred or inputs
    duplicates = Counter(name for _, name in selected)
    occurrences = Counter()
    result = []
    for index, name in selected:
        occurrences[name] += 1
        display = f"{name} [{occurrences[name]}]" if duplicates[name] > 1 else name
        result.append((index, display))
    return result


def input_device(name):
    if name:
        for index, label in microphones():
            if label == name:
                return index
        raise RuntimeError("The selected microphone is unavailable. Choose another in Settings.")
    for host in sd.query_hostapis():
        if "WASAPI" in host["name"] and host["default_input_device"] >= 0:
            return host["default_input_device"]
    return sd.default.device[0]


@dataclass
class Recording:
    stream: BinaryIO
    sample_rate: int
    frames: int

    @property
    def seconds(self):
        return self.frames / self.sample_rate


class Capture:
    def __init__(self, microphone, finished):
        self.stop_requested = threading.Event()
        self.level = 0.0
        self.thread = threading.Thread(target=self._record, args=(microphone, finished), daemon=True)
        self.thread.start()

    def stop(self):
        self.stop_requested.set()

    def _record(self, microphone, finished):
        audio = None
        # WASAPI opens an IMMDevice from this worker, which needs its own COM apartment.
        com_initialized = ctypes.windll.ole32.CoInitializeEx(None, 0) >= 0
        try:
            # The transcription worker takes ownership of the open file on success.
            audio = tempfile.TemporaryFile(mode="w+b")  # noqa: SIM115
            device = input_device(microphone)
            if device is None or device < 0:
                raise RuntimeError("Connect a microphone and try again.")
            properties = sd.query_devices(device, "input")
            options = {"device": device, "channels": 1, "dtype": "int16"}
            rate = round(properties["default_samplerate"])
            try:
                sd.check_input_settings(samplerate=16000, **options)
                rate = 16000
            except sd.PortAudioError:
                pass

            # The callback stays off disk so Windows can fill its next audio buffer on time.
            blocks = queue.Queue(maxsize=256)
            failed = threading.Event()

            def receive(data, frames, time_info, status):
                if self.stop_requested.is_set():
                    raise sd.CallbackStop
                try:
                    blocks.put_nowait(bytes(data))
                except queue.Full:
                    failed.set()
                    raise sd.CallbackAbort
                if status.input_overflow:
                    failed.set()
                    raise sd.CallbackAbort

            block_frames = max(1, rate // 50)
            frames = 0
            if not self.stop_requested.is_set():
                with sd.RawInputStream(samplerate=rate, blocksize=block_frames, callback=receive, **options) as stream:
                    while True:
                        active = stream.active
                        if active and self.stop_requested.is_set():
                            stream.abort()
                            active = False
                        if not active and blocks.empty():
                            break
                        try:
                            data = blocks.get(timeout=0.05)
                        except queue.Empty:
                            continue
                        audio.write(data)
                        frames += len(data) // 2
                        samples = np.frombuffer(data, dtype=np.int16).astype(np.float32)
                        rms = float(np.sqrt(np.mean(samples ** 2))) / 32768.0
                        self.level = min(1.0, rms ** 0.55 * 3.5)

            if failed.is_set():
                raise RuntimeError("Audio input was interrupted. Try recording again.")
            if not self.stop_requested.is_set():
                raise RuntimeError("The microphone disconnected. Choose a microphone and try again.")
            audio.seek(0)
        except (OSError, RuntimeError, sd.PortAudioError, ValueError) as error:
            if audio is not None:
                audio.close()
            finished(None, error)
        else:
            finished(Recording(audio, rate, frames), None)
        finally:
            if com_initialized:
                ctypes.windll.ole32.CoUninitialize()
