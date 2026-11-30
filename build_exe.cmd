@echo off
setlocal
cd /d "%~dp0"
rem Builds dist\Whisper flow\Whisper flow.exe. Includes NVIDIA libraries when nvidia-smi is present.
where.exe nvidia-smi.exe >nul 2>&1
if errorlevel 1 (set EXTRA=) else (set EXTRA=--extra nvidia)
uv sync --locked %EXTRA% || exit /b 1
set PYTHONPATH=%CD%

rem A running session locks the exe's files. Close it first (refused mid-dictation), then start the new build.
set RELAUNCH=
uv run --locked python -m local_dictation --quit
if errorlevel 2 (set RELAUNCH=1) else if errorlevel 1 exit /b 1

if not exist build mkdir build
uv run --locked --with pyinstaller python packaging\make_icon.py build\whisper_flow.ico
uv run --locked --with pyinstaller pyinstaller --noconfirm --clean --distpath dist --workpath build packaging\whisper_flow.spec
set BUILD_ERROR=%ERRORLEVEL%
if defined RELAUNCH if exist "dist\Whisper flow\Whisper flow.exe" start "" "dist\Whisper flow\Whisper flow.exe"
if not "%BUILD_ERROR%"=="0" exit /b %BUILD_ERROR%
echo Built "dist\Whisper flow\Whisper flow.exe"
