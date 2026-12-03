"""Dictation worker for a PC that transcribes on behalf of another one through Computer Link.

Computer Link runs `python -m local_dictation.worker` for each linked-app request, with the payload on
stdin: one JSON header line (`{"version": 1, "settings": {...}}`), then a 16-bit mono WAV file. It prints
`{"text": ..., "backend": ...}` on stdout. Errors go to stderr with a non-zero exit code.

The request process stays light: it hands the payload to a background `serve` process that keeps the
Whisper model loaded, starting that process when needed. The server exits after a period without work so
the GPU memory is released.
"""

import json
import logging
import os
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from types import SimpleNamespace

LOG = logging.getLogger("local_dictation.worker")
IDLE_SECONDS = 30 * 60
MAX_PAYLOAD = 1 << 30
DEFAULTS = {"model": "small", "device": "auto", "vocabulary": "", "clean_fillers": True, "spoken_breaks": False,
            "noise_reduction": True, "auto_gain": True}


def runtime_dir():
    base = os.environ.get("XDG_RUNTIME_DIR") or tempfile.gettempdir()
    return Path(base) / "local-dictation"


def socket_path():
    return runtime_dir() / "worker.sock"


def cache_dir():
    base = os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache"
    return Path(base) / "local-dictation" / "models"


def send_frame(connection, data):
    connection.sendall(struct.pack("<Q", len(data)) + data)


def receive_exact(connection, size):
    chunks = bytearray()
    while len(chunks) < size:
        chunk = connection.recv(min(1 << 20, size - len(chunks)))
        if not chunk:
            raise ConnectionError("The worker connection closed early.")
        chunks += chunk
    return bytes(chunks)


def receive_frame(connection):
    (size,) = struct.unpack("<Q", receive_exact(connection, 8))
    if size > MAX_PAYLOAD:
        raise ValueError("The dictation payload is too large.")
    return receive_exact(connection, size)


def parse_payload(payload):
    """Split a request into settings and (sample rate, frames, PCM bytes)."""
    line, separator, wav = payload.partition(b"\n")
    if not separator:
        raise ValueError("The request has no header line.")
    header = json.loads(line)
    if header.get("version") != 1:
        raise ValueError("Unsupported request version.")
    values = {**DEFAULTS, **{key: value for key, value in header.get("settings", {}).items() if key in DEFAULTS}}
    if wav[:4] != b"RIFF" or wav[8:12] != b"WAVE":
        raise ValueError("The request audio is not a WAV file.")
    position, rate, pcm = 12, None, None
    while position + 8 <= len(wav):
        chunk, size = struct.unpack("<4sI", wav[position:position + 8])
        body = wav[position + 8:position + 8 + size]
        if chunk == b"fmt ":
            audio_format, channels, rate, _, _, bits = struct.unpack("<HHIIHH", body[:16])
            if (audio_format, channels, bits) != (1, 1, 16):
                raise ValueError("The request audio must be 16-bit mono PCM.")
        elif chunk == b"data":
            pcm = body
        position += 8 + size + (size & 1)
    if rate is None or pcm is None:
        raise ValueError("The request audio is incomplete.")
    return SimpleNamespace(**values), rate, pcm


class Engine:
    def __init__(self):
        from .transcription import Transcriber

        self.transcriber = Transcriber(cache_dir())
        self.lock = threading.Lock()

    def handle(self, payload):
        import io

        settings, rate, pcm = parse_payload(payload)
        # The same shape as audio.Recording, without importing the capture stack on a headless worker.
        recording = SimpleNamespace(stream=io.BytesIO(pcm), sample_rate=rate, frames=len(pcm) // 2)
        with self.lock:
            text, backend = self.transcriber.transcribe(recording, settings, threading.Event())
        return {"text": text, "backend": backend or "Unknown", "host": socket.gethostname()}


def serve():
    import fcntl

    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    path = socket_path()
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    # One server per user: a second one started by a racing request finds the lock held and leaves.
    lock = open(path.parent / "worker.lock", "w")  # noqa: SIM115 - held for the server's lifetime
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        LOG.info("Another dictation worker is already running.")
        return
    path.unlink(missing_ok=True)
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(str(path))
    os.chmod(path, 0o600)
    owned = os.stat(path).st_ino
    server.listen(4)
    server.settimeout(60)
    engine = Engine()
    last_used = time.monotonic()
    LOG.info("Dictation worker listening on %s", path)
    try:
        while time.monotonic() - last_used < IDLE_SECONDS:
            try:
                connection, _ = server.accept()
            except TimeoutError:
                continue
            with connection:
                connection.settimeout(None)
                try:
                    reply = engine.handle(receive_frame(connection))
                except Exception as error:
                    LOG.exception("Dictation request failed.")
                    reply = {"error": str(error) or type(error).__name__}
                try:
                    send_frame(connection, json.dumps(reply).encode())
                except OSError:
                    LOG.warning("The requester left before the reply.")
            last_used = time.monotonic()
    finally:
        server.close()
        try:
            if os.stat(path).st_ino == owned:
                path.unlink()
        except FileNotFoundError:
            pass
        lock.close()
        LOG.info("Dictation worker stopped after %d idle minutes.", IDLE_SECONDS // 60)


def connect(start_timeout=120):
    path = socket_path()
    started = None
    deadline = time.monotonic() + start_timeout
    while True:
        client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            client.connect(str(path))
            return client
        except (FileNotFoundError, ConnectionRefusedError):
            client.close()
        if started is None:
            log = runtime_dir() / "worker.log"
            log.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            with open(log, "ab") as output:
                started = subprocess.Popen([sys.executable, "-m", "local_dictation.worker", "serve"],
                                           stdin=subprocess.DEVNULL, stdout=output, stderr=output,
                                           start_new_session=True, cwd=Path(__file__).resolve().parent.parent)
        elif started.poll() not in (None, 0):
            # Exit code 0 means another server already holds the lock; keep waiting for its socket.
            raise RuntimeError("The dictation worker could not start. See its log in " + str(runtime_dir()))
        if time.monotonic() > deadline:
            raise TimeoutError("The dictation worker took too long to start.")
        time.sleep(0.2)


def request():
    payload = sys.stdin.buffer.read(MAX_PAYLOAD + 1)
    if len(payload) > MAX_PAYLOAD:
        raise ValueError("The dictation payload is too large.")
    parse_payload(payload)  # Reject a malformed request before waking the model.
    with connect() as client:
        send_frame(client, payload)
        reply = json.loads(receive_frame(client))
    if "error" in reply:
        raise RuntimeError(reply["error"])
    sys.stdout.write(json.dumps(reply))
    sys.stdout.flush()


def main():
    try:
        if sys.argv[1:] == ["serve"]:
            serve()
        else:
            request()
    except Exception as error:
        print(f"Dictation worker: {error}", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
