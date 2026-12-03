"""Stored voice recordings, kept so a dictation can be handed off or transcribed again."""

import logging
import os
import shutil
import struct
import time
import uuid
import wave
from pathlib import Path

from .audio import Recording

LOG = logging.getLogger(__name__)
RETENTION_DAYS = 30


def save(recording, directory):
    """Copy a captured recording into a WAV file and return its path. The recording is rewound."""
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / f"{time.strftime('%Y%m%d-%H%M%S')}-{uuid.uuid4().hex[:8]}.wav"
    pending = path.with_suffix(".tmp")
    recording.stream.seek(0)
    size = recording.frames * 2
    rate = recording.sample_rate
    # A canonical 44-byte PCM header, then the captured 16-bit mono samples streamed from disk.
    header = struct.pack("<4sI4s4sIHHIIHH4sI", b"RIFF", 36 + size, b"WAVE", b"fmt ", 16, 1, 1, rate, rate * 2,
                         2, 16, b"data", size)
    with open(pending, "wb") as output:
        output.write(header)
        shutil.copyfileobj(recording.stream, output)
    pending.replace(path)
    recording.stream.seek(0)
    return path


def load(path):
    """Open a stored WAV as a Recording positioned at its first sample. The caller closes the stream."""
    with wave.open(str(path), "rb") as source:
        if source.getnchannels() != 1 or source.getsampwidth() != 2:
            raise OSError("The stored recording is not 16-bit mono audio.")
        rate, frames = source.getframerate(), source.getnframes()
    stream = open(path, "rb")  # noqa: SIM115 - ownership passes to the Recording
    stream.seek(os.path.getsize(path) - frames * 2)
    return Recording(stream, rate, frames)


def purge(directory, days=RETENTION_DAYS):
    """Delete recordings older than the retention period."""
    cutoff = time.time() - days * 86400
    for path in Path(directory).glob("*.wav"):
        try:
            if path.stat().st_mtime < cutoff:
                path.unlink()
        except OSError:
            LOG.warning("Could not remove an expired recording: %s", path.name)
    for path in Path(directory).glob("*.tmp"):
        path.unlink(missing_ok=True)
