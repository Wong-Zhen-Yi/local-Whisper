@echo off
setlocal
cd /d "%~dp0"
rem Builds "Whisper flow.exe" in the repository root. The exe runs the repository's current source, so it only
rem needs rebuilding when packaging\launcher.cs changes.
set "TARGET=%CD%\Whisper flow.exe"
set "CSC=%WINDIR%\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
if not exist "%CSC%" (
    echo The .NET Framework 4 C# compiler was not found at "%CSC%".
    exit /b 1
)

where.exe nvidia-smi.exe >nul 2>&1
if errorlevel 1 (set EXTRA=) else (set EXTRA=--extra nvidia)
uv sync --locked %EXTRA% || exit /b 1
copy /y "uv.lock" ".venv\.local-dictation-ready" >nul
set PYTHONPATH=%CD%

if not exist build mkdir build
set ICON=
uv run --locked python packaging\make_icon.py build\whisper_flow.ico && set "ICON=/win32icon:build\whisper_flow.ico"
"%CSC%" /nologo /target:winexe /optimize+ %ICON% "/out:%TARGET%" packaging\launcher.cs || exit /b 1

rem Replace a running session (it may be an older packaged build) with one started from the new exe.
uv run --locked python -m local_dictation --quit
if errorlevel 2 start "" "%TARGET%"
echo Built "%TARGET%"
