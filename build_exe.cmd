@echo off
setlocal
cd /d "%~dp0"
rem Builds "Whisper flow.exe" in the repository root from the Rust app in app\. When the build differs from
rem the current exe, a running session is replaced with the new build.
set "TARGET=%CD%\Whisper flow.exe"
set "BUILT=%CD%\app\target\release\whisper-flow.exe"

where.exe cargo.exe >nul 2>&1
if errorlevel 1 (
    echo Install Rust from https://rustup.rs, then run this file again.
    exit /b 1
)
cargo build --release --locked --manifest-path app\Cargo.toml || exit /b 1

if exist "%TARGET%" (
    fc /b "%BUILT%" "%TARGET%" >nul 2>&1
    if not errorlevel 1 exit /b 0
)

rem Close the running session so its exe can be replaced. 0: none was running, 2: it closed, 1: busy.
"%BUILT%" --quit
set QUIT=%ERRORLEVEL%
if "%QUIT%"=="1" (
    echo Whisper flow is recording or transcribing, or did not close in time. Finish the dictation, then
    echo run this file again.
    exit /b 1
)
copy /y "%BUILT%" "%TARGET%" >nul || exit /b 1
if "%QUIT%"=="2" start "" "%TARGET%"
echo Built "%TARGET%"
