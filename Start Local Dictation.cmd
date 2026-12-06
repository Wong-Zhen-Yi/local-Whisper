@echo off
setlocal
call "%~dp0build_exe.cmd" --start
if not errorlevel 1 exit /b 0
pause
exit /b 1
