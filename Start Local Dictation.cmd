@echo off
setlocal
cd /d "%~dp0"
if exist ".venv\Scripts\pythonw.exe" if exist ".venv\.local-dictation-ready" goto launch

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
type nul > ".venv\.local-dictation-ready"

:launch
start "Local Dictation" ".venv\Scripts\pythonw.exe" -m local_dictation
