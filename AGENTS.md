# Repository Guidelines

## Project Structure & Module Organization

`local_dictation/` contains the Windows desktop app. `__main__.py` coordinates recording, transcription, shortcuts, and the system tray; `ui.py` defines PySide6 widgets and styles; `windows.py` implements native hooks and clipboard insertion. Audio capture lives in `audio.py`, Whisper inference in `transcription.py`, text cleanup in `formatting.py`, and settings/history persistence in `storage.py`.

`pyproject.toml` declares dependencies, `uv.lock` pins them, and `.python-version` selects Python 3.11. `Start Local Dictation.cmd` handles setup and launches the app. There are currently no dedicated test or asset directories; icons are drawn in code.

## Build, Test, and Development Commands

Run from the repository root on Windows x64 with `uv` installed:

- `uv sync --locked` — install the locked environment.
- `uv sync --locked --extra nvidia` — include optional NVIDIA acceleration libraries.
- `uv run --locked python -m local_dictation` — launch with console output for debugging.
- `& '.\Start Local Dictation.cmd'` — use the normal launcher from PowerShell.
- `uv run --locked python -m compileall -q local_dictation` — check Python syntax without launching the GUI.

No separate build step is configured. First use downloads the selected Whisper model; subsequent transcription runs locally.

## Coding Style & Naming Conventions

Follow existing Python style: four-space indentation, `snake_case` functions and variables, `PascalCase` classes, and `UPPER_SNAKE_CASE` constants. Group standard-library, third-party, and relative imports separately. Keep Windows integration in `windows.py` and GUI changes in `ui.py`. Preserve the Qt signal/worker pattern for long-running work. No formatter or linter is configured in `pyproject.toml`.

## Testing Guidelines

No automated testing framework or coverage threshold is configured. Run the syntax check and manually verify affected behavior: hold/toggle shortcuts, cancellation, transcription, paste into Chromium, settings/history persistence, and tray shutdown. Check CPU operation and NVIDIA fallback when changing inference. If adding automated tests, use `tests/test_<module>.py` and document the runner command.

## Commit & Pull Request Guidelines

Use short imperative commit subjects, such as `Add local background noise reduction`. Keep commits focused. PRs should describe the behavior change, link related issues when applicable, and list validation performed. Include screenshots for visible UI changes and note relevant Windows/GPU conditions.

## Privacy & Agent Instructions

Keep recordings, transcripts, settings, model caches, and logs out of Git. Runtime data belongs under `%LOCALAPPDATA%\Local Dictation`. Recordings are kept in its `recordings` folder for 30 days (`recordings.py`) so they can be re-analysed; preserve that retention and the deletion with history entries. Dictation may only leave this PC for a worker PC through Computer Link linked apps (`remote.py`, `worker.py`), and local transcription must keep working offline as the fallback. Save any 3D designs and associated exports in `C:\Users\Wong Remote Box\Documents\GitHub\FreeCAD-3D-Designs` unless explicitly directed elsewhere.
