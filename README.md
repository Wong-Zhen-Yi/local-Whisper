# Local Dictation

Local Dictation (the app is called Whisper flow) is a Windows voice-typing app powered by Whisper. Everything runs on this PC. After the one-time model download it works offline, and it has no account, subscription, API key or usage quota.

## Start

Double-click **Start Local Dictation.cmd** in the repository folder, or type **flow** in a terminal. On a new PC it builds **Whisper flow.exe** with [Rust](https://rustup.rs) and installs Python with the locked Whisper dependencies through [uv](https://docs.astral.sh/uv/getting-started/installation/). NVIDIA acceleration is installed when `nvidia-smi.exe` is available. After that you can open **Whisper flow.exe** directly, or type **flow** again. If Whisper flow is already running, **flow** brings its window forward and returns the prompt. Windows x64 and the Microsoft Edge WebView2 Runtime, which ships with Windows 11, are required.

1. Click into the text field where you want to type.
2. Hold **Mouse 4** (the first side button, usually Back) or **Ctrl + Windows** to speak, then release to transcribe. For hands-free dictation, press **Ctrl + F8** to start and again to finish. Press **Esc** to cancel.
3. If you switch windows before the transcript is ready, press **Ctrl + V** where you want it. Some apps, including apps running as administrator, need a manual paste.

Whisper flow lives in the system tray. Closing its window keeps the shortcuts working. Open the window again from the tray icon or by opening the exe again. To stop the app, choose **Quit** from the tray menu.

While it runs, Local Dictation reserves Mouse 4, including from the tray. Choosing a keyboard shortcut in Settings gives Mouse 4 back its usual Back action.

## How it stays light

- The app is a single native Rust executable of about 3 MB. Waiting in the tray, it uses about 2 MB of private memory and no CPU.
- The window is a WebView2 page that exists only while it is open. Closing it ends its browser processes.
- Whisper runs in a separate Python process that starts when you start dictating, so the model loads while you speak. It stays loaded for 3 minutes after your last dictation, so follow-up dictations are quick, and then it exits and frees its memory, including GPU memory. You can change that time on the **Dictation** page, or set it to 0 to keep Whisper loaded. To unload it right away, click **Unload now** there or **Unload Whisper model** in the tray menu.

## Settings

- Dictation uses English. Pick a microphone and the **Base** or **Small** model. Small is more accurate. Base is faster and uses less memory. **Automatic** tries NVIDIA acceleration and falls back to the CPU. **CPU** skips the GPU. Settings shows the app's memory use and whether Whisper is loaded.
- **Reduce background noise** is on by default. It runs before transcription and helps with steady sounds such as fan noise and microphone hiss.
- You can change either global shortcut, turn off automatic paste, or stop saving dictation history. Use **History** to copy, delete or transcribe entries again.
- **Transcribe** is separate from dictation. Record a meeting, podcast, or earnings call from **Input** (microphones) and **Output** (what this PC is playing), separately or together. **Auto** on a side keeps the clearest device there. A device you check is always included. Text appears on the page while you record. The player under the transcript, and the one in History, plays the saved audio. Click **Transcribe** for a full pass, or come back later from History. You can also choose a recording you already have (WAV, MP3, M4A, FLAC, OGG, MP4, MKV, WebM). Whisper runs on this PC. The audio is kept with History for 30 days.
- For **Chrome Remote Desktop**, turn on **Type with keyboard instead of paste** and keep automatic paste on. The transcript is then sent as keystrokes, so an old transcript on the remote clipboard can't be pasted. Keep the remote text field focused until typing finishes, and press **Esc** to stop. Both PCs need the same keyboard layout. If the local layout can't type a character, the transcript stays ready to copy instead. Line breaks are typed as **Shift + Enter** so chat forms aren't submitted.
- In **Dictionary**, enter names and terms one per line. Use `open eye => OpenAI` to replace a phrase. Settings also offers light filler-word removal and optional spoken line breaks.

## Local storage

Models, settings, logs and optional transcript history live under `%LOCALAPPDATA%\Local Dictation`. Each recording is saved as a WAV file in its `recordings` folder so you can use **Transcribe** from History. Meeting recordings are kept the same way, including ones you have not transcribed yet. Imported files are normalized to that WAV format. A recording is deleted after 30 days, when its history entry is deleted, or when history is cleared. Dictation has no time limit; it is limited only by free disk space.

The latest transcript stays on the Windows clipboard so you can paste it by hand. Automatic insertion also uses the clipboard, unless keyboard typing is on. Clipboard entries are marked so they stay out of Windows clipboard history and cloud sync. Text you paste into other apps follows those apps' rules. Turn off **Save new transcripts in local history** to stop saving new entries. **Clear history** erases the ones already saved.

## Development

- `cargo test --manifest-path app/Cargo.toml` runs the tests for settings and history storage, recordings, the Whisper engine protocol and keyboard typing.
- `cargo clippy --manifest-path app/Cargo.toml --all-targets` lints the app.
- `build_exe.cmd` builds the release exe, copies it to the repository root and restarts a running session (unless it is in the middle of a dictation).
- `uv run --locked python -m compileall -q local_dictation` checks the Python syntax.

The app is in `app/`: native Win32 for the tray, hotkeys, recording and indicator, and `app/ui/index.html` for the window. `local_dictation/` holds the Python side of Whisper, built on [faster-whisper](https://github.com/SYSTRAN/faster-whisper).
