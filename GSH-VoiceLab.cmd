@echo off
setlocal
set "APP=%~dp0build\GSH-Local\GSH-Local.exe"
set "VOICE_ROOT=%~dp0models\voice-lab"
if not exist "%APP%" if exist "%~dp0voice-lab\install-sensevoice.ps1" (
  set "APP=%~dp0GSH-Local.exe"
  set "VOICE_ROOT=%~dp0voice-lab\models"
  if exist "%~dp0..\..\GSH\Local\build.ps1" set "VOICE_ROOT=%~dp0..\..\models\voice-lab"
)
if not exist "%APP%" (
  echo Build the desktop app with .\GSH\Local\build.ps1 first.
  pause
  exit /b 1
)
if not defined GSH_VOICE_LAB_HOME if not defined GSH_VOICE_HOME set "GSH_VOICE_LAB_HOME=%VOICE_ROOT%"
set "GSH_VOICE_LAB=1"
start "" "%APP%"
