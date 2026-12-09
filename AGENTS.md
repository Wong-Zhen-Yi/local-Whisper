# Repository Guidelines

## Project Structure & Module Organization

`app/` is the Windows app, a Rust crate (`whisper-flow`, edition 2024) with a library of testable parts and a binary that wires them to Win32.

- Library (`app/src/lib.rs`): `settings.rs` and `history.rs` handle storage (`settings.json`, `history.sqlite3`); `recordings.rs` writes the WAV files and purges them after 30 days; `engine.rs` runs the Whisper process and speaks its protocol; `typing.rs` plans and sends keyboard input; `log.rs` writes the log.
- Binary: `main.rs` owns the hidden main window, the tray, single-instance handling and `--quit`/`--tray`. `app.rs` is the dictation controller, including long-form session recording and file transcription. Native integration lives in `hotkeys.rs`, `audio.rs` (WASAPI via cpal), `overlay.rs` (the GDI indicator), `win.rs` and `webui.rs`.
- `app/ui/index.html` is the Dictation, Transcribe, History, Dictionary and Settings window. It is embedded in the exe and shown in a WebView2 window that is created on open and destroyed on close. Meeting recordings and long-form imports keep a WAV with the History entry for post analysis and **Transcribe**.

`local_dictation/` is the Python side of Whisper: `worker.py` (the `--stdio` engine and `--once`), `transcription.py` and `formatting.py`. `pyproject.toml` and `uv.lock` pin it to `faster-whisper`, and `.python-version` selects Python 3.11. `flow` opens the app from a terminal and returns the prompt. `Start Local Dictation.cmd` builds the exe if it is missing, starts it and syncs the Python environment. `build_exe.cmd` builds the release exe into the repository root.

## Build, Test, and Development Commands

Run from the repository root on Windows x64 with Rust (MSVC) and `uv` installed:

- `cargo test --manifest-path app/Cargo.toml` — run the tests in `app/tests/`.
- `cargo clippy --manifest-path app/Cargo.toml --all-targets` and `cargo fmt --manifest-path app/Cargo.toml` — lint and format (`app/rustfmt.toml`).
- `cargo run --manifest-path app/Cargo.toml` — debug build (`-- --tray` starts without the window).
- `build_exe.cmd` — release build to `Whisper flow.exe`, replacing a running session.
- `uv sync --locked [--extra nvidia]` — install the Python environment.
- `uv run --locked python -m compileall -q local_dictation` — check the Python syntax.

## Coding Style & Naming Conventions

Rust: four-space indentation, `snake_case`/`PascalCase`/`UPPER_SNAKE_CASE`, standard, external and crate imports in separate groups. Keep every `unsafe` block small, with a `// SAFETY:` comment. The UI thread must never block: slow work runs on a thread that posts an `Event` back with `post_event`, and work that pumps messages (opening WebView2, the tray menu) goes through `Deferred`. Keep Win32 helpers in `win.rs` and window markup in `app/ui/index.html`. Python follows the existing style in `local_dictation/`.

The window targets WebView2, which is evergreen Chromium, so the page may use any feature Chromium ships, including Baseline newly available features such as `light-dark()`, `<dialog>` with invoker commands and `@starting-style`.

## Testing Guidelines

Tests live in `app/tests/<module>.rs` and cover the library modules at their public interfaces. The engine tests run a stand-in worker with the repository's `.venv` Python and skip themselves when it is missing. For changes outside the library, run the tests and check by hand: hold/toggle shortcuts, cancel, transcription, paste into Chromium, remote typing, settings/history persistence, opening and closing the window, and quitting from the tray. When you change inference, check CPU operation and the NVIDIA fallback. Keep the idle footprint low: in the tray the app should hold a few MB of private memory, with no WebView2 or Python processes.

## Commit & Pull Request Guidelines

Use short imperative commit subjects, such as `Add local background noise reduction`. Keep commits focused. PRs should describe the behavior change, link related issues when applicable, and list the validation performed. Include screenshots for visible UI changes and note relevant Windows/GPU conditions.

## Privacy & Agent Instructions

Keep recordings, transcripts, settings, model caches and logs out of Git. Runtime data belongs under `%LOCALAPPDATA%\Local Dictation`. Recordings are kept in its `recordings` folder for 30 days (`app/src/recordings.rs`) so they can be transcribed again; preserve that retention and the deletion with history entries. Dictation never leaves this PC: Whisper runs locally in the process started by `app/src/engine.rs` and must keep working offline. Save any 3D designs and associated exports in `C:\Users\Wong Remote Box\Documents\GitHub\FreeCAD-3D-Designs` unless explicitly directed elsewhere.
