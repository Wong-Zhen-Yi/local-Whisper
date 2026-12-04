"""Dictation worker: turns recordings into text with Whisper.

A request is one JSON header line (`{"version": 1, "settings": {...}}`) followed by a 16-bit mono WAV
file, or only the header line with the WAV file's path in `"audio"`, which is then streamed from disk. A
reply is `{"text": ..., "backend": ...}`, or `{"error": ...}`.

`--once` reads one request from stdin, prints the reply and exits. Errors go to stderr with a non-zero
exit code.

`--stdio MODEL DEVICE` is how the Windows app transcribes. It starts this process when a recording starts,
so Whisper loads while the user is still speaking, then sends each request as a frame on stdin (an 8-byte
little-endian length, then the payload) and reads each reply as a frame on stdout. Closing stdin ends the
process, which is how the app frees the model's memory after a few idle minutes.
"""

import io
import json
import logging
import os
import socket
import struct
import sys
import threading
from pathlib import Path
from types import SimpleNamespace

LOG = logging.getLogger("local_dictation.worker")
MAX_PAYLOAD = 1 << 30
DEFAULTS = {"model": "small", "device": "auto", "vocabulary": "", "clean_fillers": True, "spoken_breaks": False,
            "noise_reduction": True, "auto_gain": True}


def cache_dir():
    if sys.platform == "win32":
        # The same model cache the Windows app has always used, so no model downloads twice.
        base = os.environ.get("LOCALAPPDATA") or Path.home() / "AppData" / "Local"
        return Path(base) / "Local Dictation" / "models"
    base = os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache"
    return Path(base) / "local-dictation" / "models"


def open_wav(stream):
    """Check a 16-bit mono WAV stream and leave it at the first sample. Returns (sample rate, frames)."""
    head = stream.read(12)
    if head[:4] != b"RIFF" or head[8:12] != b"WAVE":
        raise ValueError("The request audio is not a WAV file.")
    rate = None
    while True:
        chunk = stream.read(8)
        if len(chunk) < 8:
            raise ValueError("The request audio is incomplete.")
        name, size = struct.unpack("<4sI", chunk)
        if name == b"data":
            if rate is None:
                raise ValueError("The request audio is incomplete.")
            return rate, size // 2
        body = stream.read(size + (size & 1))
        if name == b"fmt ":
            audio_format, channels, rate, _, _, bits = struct.unpack("<HHIIHH", body[:16])
            if (audio_format, channels, bits) != (1, 1, 16):
                raise ValueError("The request audio must be 16-bit mono PCM.")


def open_request(payload):
    """Split a request into settings and the recording, read from the WAV after the header line or from
    the file the header names in `audio`. The caller closes `recording.stream`."""
    line, separator, wav = payload.partition(b"\n")
    if not separator:
        raise ValueError("The request has no header line.")
    header = json.loads(line)
    if header.get("version") != 1:
        raise ValueError("Unsupported request version.")
    values = {**DEFAULTS, **{key: value for key, value in header.get("settings", {}).items() if key in DEFAULTS}}
    stream = open(header["audio"], "rb") if header.get("audio") else io.BytesIO(wav)  # noqa: SIM115
    try:
        rate, frames = open_wav(stream)
    except Exception:
        stream.close()
        raise
    # The recording shape transcription.py reads.
    return SimpleNamespace(**values), SimpleNamespace(stream=stream, sample_rate=rate, frames=frames)


class Engine:
    def __init__(self):
        from .transcription import Transcriber

        self.transcriber = Transcriber(cache_dir())
        self.lock = threading.Lock()

    def handle(self, payload):
        settings, recording = open_request(payload)
        with recording.stream, self.lock:
            text, backend = self.transcriber.transcribe(recording, settings, threading.Event())
        return {"text": text, "backend": backend or "Unknown", "host": socket.gethostname()}


def read_payload():
    payload = sys.stdin.buffer.read(MAX_PAYLOAD + 1)
    if len(payload) > MAX_PAYLOAD:
        raise ValueError("The dictation payload is too large.")
    open_request(payload)[1].stream.close()  # Reject a malformed request before waking the model.
    return payload


def once():
    """Transcribe one request in this process, then exit and free the model."""
    payload = read_payload()
    reply = Engine().handle(payload)
    sys.stdout.write(json.dumps(reply))
    sys.stdout.flush()


def read_exact(stream, size):
    """Read exactly `size` bytes, or return None at the end of the stream."""
    data = bytearray()
    while len(data) < size:
        chunk = stream.read(size - len(data))
        if not chunk:
            return None
        data += chunk
    return bytes(data)


def serve_stdio(model, device):
    """Answer framed requests on stdin until it closes."""
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    requests = sys.stdin.buffer
    # Replies own the real stdout. Anything else printed, by Python or native libraries, goes to stderr.
    replies = os.fdopen(os.dup(sys.stdout.fileno()), "wb")
    os.dup2(sys.stderr.fileno(), sys.stdout.fileno())
    sys.stdout = sys.stderr
    engine = Engine()
    try:
        engine.transcriber.load(model, device)
    except Exception:
        # The first request loads again and reports the problem.
        LOG.exception("Whisper could not load ahead of the first request.")
    while True:
        header = read_exact(requests, 8)
        if header is None:
            return
        (size,) = struct.unpack("<Q", header)
        if size > MAX_PAYLOAD:
            raise ValueError("The dictation payload is too large.")
        payload = read_exact(requests, size)
        if payload is None:
            return
        try:
            reply = engine.handle(payload)
        except Exception as error:
            LOG.exception("Dictation request failed.")
            reply = {"error": str(error) or type(error).__name__}
        data = json.dumps(reply).encode()
        replies.write(struct.pack("<Q", len(data)) + data)
        replies.flush()


def main():
    try:
        if sys.argv[1:] == ["--once"]:
            once()
        elif len(sys.argv) == 4 and sys.argv[1] == "--stdio":
            serve_stdio(sys.argv[2], sys.argv[3])
        else:
            raise ValueError("Usage: python -m local_dictation.worker --once | --stdio MODEL DEVICE")
    except Exception as error:
        print(f"Dictation worker: {error}", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
