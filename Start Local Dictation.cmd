@echo off
setlocal
cd /d "%~dp0"
rem Prepares the Python environment Whisper runs in, brings Whisper flow.exe up to date with the code,
rem then starts it. The ready marker holds a copy of uv.lock, so changed dependencies are installed on the
rem next launch. Python is ready before the app starts, so a dictation never races the install.

set "READY="
if exist ".venv\Scripts\python.exe" if exist ".venv\.local-dictation-ready" (
    fc /b "uv.lock" ".venv\.local-dictation-ready" >nul 2>&1
    if not errorlevel 1 set "READY=1"
)
if not defined READY (
    where.exe uv.exe >nul 2>&1
    if errorlevel 1 (
        echo Whisper flow needs uv to set up transcription. Install it from
        echo https://docs.astral.sh/uv/getting-started/installation/ and run this file again.
        pause
        exit /b 1
    )
    echo Preparing Whisper...
    rem Close a running session first, so its Whisper process doesn't hold files uv replaces.
    if exist "Whisper flow.exe" "Whisper flow.exe" --quit
    where.exe nvidia-smi.exe >nul 2>&1
    if errorlevel 1 (
        uv sync --locked
    ) else (
        uv sync --locked --extra nvidia
    )
    if errorlevel 1 (
        echo Setup failed. See the error above.
        pause
        exit /b 1
    )
    copy /y "uv.lock" ".venv\.local-dictation-ready" >nul
)

rem With Rust installed, rebuild from the current code (quick when nothing changed); a new PC needs it.
where.exe cargo.exe >nul 2>&1
if not errorlevel 1 (
    call build_exe.cmd
    if errorlevel 1 if not exist "Whisper flow.exe" (
        echo Build failed. See the error above.
        pause
        exit /b 1
    )
) else if not exist "Whisper flow.exe" (
    echo Install Rust from https://rustup.rs, then run this file again to build Whisper flow.
    pause
    exit /b 1
)
start "" "Whisper flow.exe"
