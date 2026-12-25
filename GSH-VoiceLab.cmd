@echo off
setlocal
set "APP=%~dp0build\GSH-Local\GSH-VoiceLab.exe"
if not exist "%APP%" set "APP=%~dp0build\GSH-Local\GSH-Local.exe"
if not exist "%APP%" (
  echo Build the desktop app with .\GSH\Local\build.ps1 first.
  pause
  exit /b 1
)
if not defined GSH_VOICE_LAB_XASR_STREAM_URL if not defined GSH_VOICE_LAB_XASR_URL (
  echo Set GSH_VOICE_LAB_XASR_STREAM_URL or GSH_VOICE_LAB_XASR_URL before starting the isolated voice path.
)
if not defined GSH_VOICE_LAB_SENSEVOICE_URL (
  echo Set GSH_VOICE_LAB_SENSEVOICE_URL before starting the isolated voice path.
)
set "GSH_VOICE_LAB=1"
start "" "%APP%"
