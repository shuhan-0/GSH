@echo off
setlocal
if not exist "%~dp0build\GSH-Local\GSH-Local.exe" (
  echo Build the desktop app with .\GSH\Local\build.ps1 first.
  pause
  exit /b 1
)
start "" "%~dp0build\GSH-Local\GSH-Local.exe"
