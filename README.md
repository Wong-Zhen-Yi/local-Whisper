# Local Dictation

Local Dictation is a Windows voice-typing app powered by Whisper. It works offline after the one-time model download and has no account, subscription, API key, or usage quota.

## Start

Double-click **Whisper flow.exe** in the repository folder, or **Start Local Dictation.cmd**. Run `build_exe.cmd` once to create the exe. It starts the app from the repository's current code, so it stays up to date after you pull changes and only needs rebuilding if `packaging\launcher.cs` changes. On a new PC, the launcher uses [uv](https://docs.astral.sh/uv/getting-started/installation/) to install Python and the locked dependencies. The app downloads the multilingual **Small** Whisper model on first launch, about 484 MB. Windows x64 is required. NVIDIA acceleration is installed when `nvidia-smi.exe` is available. You can also install it explicitly with `uv sync --locked --extra nvidia`.

1. Open a text field in the app where you want to type.
2. Hold **Mouse 4** (the first side button, usually Back) or **Ctrl + Windows** to speak, then release to transcribe. For hands-free dictation, press **Ctrl + F8** to start and again to finish. Press **Esc** to cancel.
3. If you change windows before the transcript is ready, press **Ctrl + V** where you want it. Some apps, including apps running as administrator, may also require manual paste.

Closing the main window keeps the shortcuts active in the system tray. Open the app again from its tray icon or launcher. To stop it, choose **Quit** from the tray menu. After you update the code, open the exe or launcher again: it installs any changed dependencies and replaces an older running session, unless a dictation is in progress.

Local Dictation reserves Mouse 4 while it is running, including in the tray. Choosing a keyboard shortcut in Settings restores Mouse 4’s usual Back action.

## Worker PC through Computer Link

Whisper flow can send dictation to another PC on your tailnet and do no transcription on this PC. It uses the **Linked apps** feature of [Computer Link](https://github.com/Wong-Zhen-Yi/computer-link): `computer-link.exe` must be on `PATH` on this PC, and the worker PC must run a Computer Link host that offers the `whisper-flow` linked app.

- With **Transcribe on a worker PC through Computer Link** on (the default), the app checks for worker PCs at startup and every minute. Settings shows which worker PC it found. When one is online, the recording goes there and the Whisper model doesn't load on this PC. If no worker is found, or the worker fails, this PC transcribes. It then loads the selected model in the background.
- When you dictate into a focused Computer Link session window, the transcript is typed on the remote desktop through `computer-link type`, with no remote clipboard or matching keyboard layouts. If that fails, the app pastes instead.

Set up a Linux worker PC (x86-64, NVIDIA optional) from a copy of this repository:

```sh
uv sync --locked --extra nvidia          # or without --extra on a CPU-only PC
computer-link linked register --app whisper-flow -- "$PWD/.venv/bin/python" -m local_dictation.worker
```

Each request runs `python -m local_dictation.worker` with a JSON header line and a WAV file on stdin. That process passes the request to a background worker, which keeps Whisper loaded and exits after 30 idle minutes. Models are cached in `~/.cache/local-dictation/models`, and the worker log is in `$XDG_RUNTIME_DIR/local-dictation/worker.log`.

## Settings

- Dictation uses English. Select a microphone and the **Base** or **Small** model. Small is more accurate; Base is faster. Settings shows the loaded model, whether it runs on the NVIDIA GPU or CPU, and how much RAM and GPU memory the app is using. Use **Automatic** to try NVIDIA acceleration with a CPU fallback, or select **CPU** directly.
- **Reduce background noise** is on by default. It runs locally before transcription and helps with steady sounds like fan noise and microphone hiss. With the Base model, audio that clipped because the microphone was too loud is repaired before transcription.
- Change either global shortcut, turn off automatic paste, or disable local transcript history. Use **History** to copy or delete saved entries.
- For **Chrome Remote Desktop**, enable **Type with keyboard instead of paste** in Settings and keep automatic paste enabled. This sends the new transcript as physical keystrokes, bypassing the remote clipboard so an old transcript cannot be pasted. Keep the remote text field focused until typing finishes; press **Esc** to stop. Both PCs need matching keyboard layouts. Characters unavailable on the local keyboard layout leave the transcript ready to copy instead. Line breaks use **Shift + Enter** to avoid submitting chat forms.
- In **Dictionary**, enter names and terms one per line. Use `open eye => OpenAI` to replace a phrase. Settings also offers light filler removal and optional spoken line breaks in English.

## Local storage

Models, settings, and optional transcript history live under `%LOCALAPPDATA%\Local Dictation`. Each recording is saved as a WAV file in its `recordings` folder, so a dictation can be handed to a worker PC or transcribed again with **Transcribe again** in History. Recordings are deleted after 30 days, when their history entry is deleted, or when history is cleared. A recording sent to a worker PC travels over Computer Link's encrypted connection and is processed in memory there. Dictation has no built-in duration limit and uses available temporary disk space. The app transcribes speech in chunks for long sessions.

The app leaves the latest transcript on the Windows clipboard for manual paste. By default, automatic insertion also uses the clipboard; remote typing sends keystrokes instead. Clipboard entries are marked to exclude them from Windows clipboard history and cloud sync. Text subsequently pasted into other apps is subject to those apps’ behavior. Disable **Save new transcripts in local history** to stop writing new entries. Use **Clear history** to erase entries already saved.

## Development checks

Run `uv run --locked python -m compileall -q local_dictation` for syntax and `uv run --locked python -m unittest discover -s tests` for keyboard delivery regression tests on Windows.

The speech engine is [faster-whisper](https://github.com/SYSTRAN/faster-whisper).
