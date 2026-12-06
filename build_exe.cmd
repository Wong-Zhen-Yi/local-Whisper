@echo off
setlocal
cd /d "%~dp0"
set "TARGET=%CD%\Whisper flow.exe"
set "BUILT=%CD%\app\target\release\whisper-flow.exe"

where.exe cargo.exe >nul 2>&1
if errorlevel 1 goto prebuilt
cargo build --release --locked --manifest-path app\Cargo.toml
if errorlevel 1 (
    if "%~1"=="--start" goto prebuilt
    exit /b 1
)
if exist "%TARGET%" (
    fc /b "%BUILT%" "%TARGET%" >nul 2>&1
    if not errorlevel 1 goto current
)

rem The freshly built Rust exe can stop both app versions without invoking the old launcher.
"%BUILT%" --quit
set "QUIT=%ERRORLEVEL%"
if not "%QUIT%"=="0" if not "%QUIT%"=="2" goto busy
copy /y "%BUILT%" "%TARGET%" >nul || exit /b 1
echo Built "%TARGET%"
if "%~1"=="--start" goto setup
if "%QUIT%"=="2" start "" "%TARGET%"
exit /b 0

:current
if "%~1"=="--start" goto setup
exit /b 0

:prebuilt
if "%~1"=="--start" if exist "%TARGET%" (
    if exist "%BUILT%" (
        fc /b "%BUILT%" "%TARGET%" >nul 2>&1
        if not errorlevel 1 goto setup
    )
    rem When no build is available, only call --quit on a recognized native exe.
    powershell.exe -NoProfile -Command "if ((Get-Item -LiteralPath 'Whisper flow.exe').VersionInfo.OriginalFilename -ne 'whisper-flow.exe') { exit 1 }"
    if not errorlevel 1 goto setup
)
echo Install Rust from https://rustup.rs, then run this file again to build Whisper flow.
exit /b 1

:setup
if exist ".venv\Scripts\python.exe" if exist ".venv\.local-dictation-ready" (
    fc /b "uv.lock" ".venv\.local-dictation-ready" >nul 2>&1
    if not errorlevel 1 goto launch
)

where.exe uv.exe >nul 2>&1
if errorlevel 1 (
    echo Whisper flow needs uv to set up transcription. Install it from
    echo https://docs.astral.sh/uv/getting-started/installation/ and run this file again.
    exit /b 1
)
"%TARGET%" --quit
if errorlevel 3 goto busy
if errorlevel 1 if not errorlevel 2 goto busy
echo Preparing Whisper...
set "EXTRA="
where.exe nvidia-smi.exe >nul 2>&1
if not errorlevel 1 set "EXTRA=--extra nvidia"
uv sync --locked %EXTRA% || exit /b 1
copy /y "uv.lock" ".venv\.local-dictation-ready" >nul || exit /b 1

:launch
start "" "%TARGET%"
exit /b %ERRORLEVEL%

:busy
echo Whisper flow is busy or could not close. Finish the dictation or quit it, then try again.
exit /b 1
