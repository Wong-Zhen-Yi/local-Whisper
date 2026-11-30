@echo off
setlocal
cd /d "%~dp0"
rem Builds dist\Whisper flow\Whisper flow.exe. Includes NVIDIA libraries when nvidia-smi is present.
where.exe nvidia-smi.exe >nul 2>&1
if errorlevel 1 (set EXTRA=) else (set EXTRA=--extra nvidia)
uv sync --locked %EXTRA% || exit /b 1
set PYTHONPATH=%CD%
if not exist build mkdir build
uv run --locked --with pyinstaller python packaging\make_icon.py build\whisper_flow.ico
uv run --locked --with pyinstaller pyinstaller --noconfirm --clean --distpath dist --workpath build packaging\whisper_flow.spec || exit /b 1
echo Built "dist\Whisper flow\Whisper flow.exe"
