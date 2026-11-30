@echo off
setlocal
cd /d "%~dp0"
rem The ready marker holds a copy of uv.lock, so changed dependencies are installed on the next launch.
if exist ".venv\Scripts\pythonw.exe" if exist ".venv\.local-dictation-ready" (
    fc /b "uv.lock" ".venv\.local-dictation-ready" >nul 2>&1
    if not errorlevel 1 goto launch
    echo Updating Local Dictation...
)

where.exe uv.exe >nul 2>&1
if errorlevel 1 (
    echo Install uv from https://docs.astral.sh/uv/getting-started/installation/ and run this file again.
    pause
    exit /b 1
)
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

:launch
rem A running session with older code closes itself and this launch takes over.
start "Local Dictation" ".venv\Scripts\pythonw.exe" -m local_dictation
