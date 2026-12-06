@echo off
rem Double-click to run the Darner one-click tester (README.md next to this file).
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0tester.ps1" %*
echo.
pause
