"""Hand dictation to a worker PC through Computer Link's linked apps.

Contract with Computer Link (`computer-link linked ...`):
- `linked devices --app whisper-flow --json` prints the online PCs offering the worker.
- `linked run --app whisper-flow --device NAME` sends stdin to the worker and returns its stdout and exit
  code, or exits 69 when no PC is available or the connection fails.
- `type --app "Whisper flow"` types stdin into the focused Computer Link session.

The worker payload is one JSON header line followed by a 16-bit mono WAV file (see `worker.py`).
"""

import json
import logging
import os
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import asdict

LOG = logging.getLogger(__name__)
APP_ID = "whisper-flow"
SENDER = "Whisper flow"
NO_WORKER = 69
WORKER_SETTINGS = ("model", "device", "vocabulary", "clean_fillers", "spoken_breaks", "noise_reduction", "auto_gain")
CREATE_NO_WINDOW = 0x08000000 if sys.platform == "win32" else 0


class RemoteError(RuntimeError):
    pass


def program():
    """The Computer Link executable, or None when it is not installed."""
    return shutil.which("computer-link")


def _run(arguments, data=b"", timeout=15):
    exe = program()
    if exe is None:
        raise RemoteError("Computer Link is not installed.")
    return subprocess.run([exe, *arguments], input=data, capture_output=True, timeout=timeout,
                          creationflags=CREATE_NO_WINDOW, check=False)


def workers():
    """Names of online PCs offering the dictation worker. Empty when none or Computer Link is missing."""
    try:
        result = _run(["linked", "devices", "--app", APP_ID, "--json"], timeout=20)
    except (OSError, RemoteError, subprocess.TimeoutExpired) as error:
        LOG.info("Worker PC lookup failed: %s", error)
        return []
    if result.returncode:
        LOG.info("Worker PC lookup failed: %s", result.stderr.decode(errors="replace").strip())
        return []
    try:
        return [device["name"] for device in json.loads(result.stdout) if device.get("name")]
    except (ValueError, TypeError, AttributeError):
        LOG.warning("Computer Link listed worker PCs in an unexpected format.")
        return []


def transcribe(device, wav_path, settings, canceled):
    """Transcribe a stored WAV on `device`. Returns the transcript text. Raises RemoteError on failure."""
    exe = program()
    if exe is None:
        raise RemoteError("Computer Link is not installed.")
    header = json.dumps({"version": 1, "settings": {key: asdict(settings)[key] for key in WORKER_SETTINGS}})
    # The payload goes through a spooled file so long recordings never sit in memory twice.
    with tempfile.TemporaryFile() as payload, open(wav_path, "rb") as audio:
        payload.write(header.encode() + b"\n")
        shutil.copyfileobj(audio, payload)
        payload.seek(0)
        process = subprocess.Popen([exe, "linked", "run", "--app", APP_ID, "--device", device], stdin=payload,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, creationflags=CREATE_NO_WINDOW)
        # A cold worker loads Whisper first; after that, transcription runs far faster than real time.
        seconds = max(0, os.path.getsize(wav_path) - 44) / 32000
        stdout, stderr = _wait(process, canceled, 90 + 2 * seconds, f"{device} took too long to respond.")
    if process.returncode:
        reason = stderr.decode(errors="replace").strip().splitlines()
        raise RemoteError(reason[-1] if reason else f"The worker on {device} exited with {process.returncode}.")
    try:
        return json.loads(stdout)["text"]
    except (ValueError, KeyError, TypeError) as error:
        raise RemoteError(f"The worker on {device} sent an unreadable reply.") from error


def _wait(process, canceled, timeout, late):
    """Wait for `process` while draining its pipes, so a full pipe can never stall it. Returns (stdout, stderr)."""
    deadline = time.monotonic() + timeout
    while True:
        try:
            return process.communicate(timeout=0.1)
        except subprocess.TimeoutExpired:
            if canceled.is_set() or time.monotonic() > deadline:
                process.kill()
                process.communicate()
                raise RemoteError("canceled" if canceled.is_set() else late) from None


def type_text(text, canceled):
    """Type `text` into the focused Computer Link session. Returns an error message, or "" on success.

    Setting `canceled` stops Computer Link, so no further text is typed.
    """
    exe = program()
    if exe is None:
        return "Computer Link is not installed."
    try:
        process = subprocess.Popen([exe, "type", "--app", SENDER], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE, creationflags=CREATE_NO_WINDOW)
        process.stdin.write(text.encode("utf-8"))
        process.stdin.close()
        _, stderr = _wait(process, canceled, 120, "Computer Link did not finish typing in time.")
    except (OSError, RemoteError) as error:
        return str(error) or "Computer Link did not respond."
    if process.returncode:
        reason = stderr.decode(errors="replace").strip().splitlines()
        return reason[-1] if reason else "Computer Link could not type the transcript."
    return ""
