"""PyInstaller entry point for the Whisper flow executable."""
import os
import sys

# A windowed build has no console; download progress bars must not write to a missing stream.
if sys.stdout is None:
    sys.stdout = open(os.devnull, "w", encoding="utf-8")
if sys.stderr is None:
    sys.stderr = open(os.devnull, "w", encoding="utf-8")

from local_dictation.__main__ import main

if __name__ == "__main__":
    raise SystemExit(main())
