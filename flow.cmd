@echo off
setlocal
cd /d "%~dp0"

rem Put `flow` on PATH for new terminals. %USERPROFILE%\.local\bin is already the user bin.
set "BIN=%USERPROFILE%\.local\bin"
set "SHIM=%BIN%\flow.cmd"
if not exist "%BIN%" mkdir "%BIN%"
findstr /L /C:"%~f0" "%SHIM%" >nul 2>&1
if errorlevel 1 (
    >"%SHIM%" echo @echo off
    >>"%SHIM%" echo call "%~f0" %%*
    >>"%SHIM%" echo exit /b %%ERRORLEVEL%%
)

if not exist "%~dp0Whisper flow.exe" (
    call "%~dp0build_exe.cmd" --start
    exit /b %ERRORLEVEL%
)
start "" "%~dp0Whisper flow.exe"
exit /b 0
