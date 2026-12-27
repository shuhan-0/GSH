# Install the Windows x64 FunASR CLI and the SenseVoiceSmall Q8 GGUF.
[CmdletBinding()]
param([string]$Destination = '')

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
if (!$Destination) { $Destination = $env:GSH_VOICE_LAB_HOME }
if (!$Destination) { $Destination = $env:GSH_VOICE_HOME }
if (!$Destination) {
    # Source and build/GSH-Local share weights outside the replaceable build.
    $root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
    $Destination = if (Test-Path -LiteralPath (Join-Path $root 'GSH\Local\build.ps1')) {
        Join-Path $root 'models\voice-lab'
    } else {
        Join-Path $PSScriptRoot 'models'
    }
}
$Destination = [IO.Path]::GetFullPath($Destination)

function Assert-VoiceFile([string]$File, [string]$Hash) {
    if ((Get-FileHash -LiteralPath $File -Algorithm SHA256).Hash -ne $Hash) {
        throw "Unexpected SHA256 for $File. Check the file before replacing it."
    }
}

function Install-VoiceFile([string]$Url, [string]$RelativePath, [string]$Hash, [string]$ZipHash) {
    $file = Join-Path $Destination $RelativePath
    if (Test-Path -LiteralPath $file -PathType Leaf) {
        Assert-VoiceFile $file $Hash
        Write-Host "Verified $file"
        return
    }
    $null = New-Item -ItemType Directory -Force -Path (Split-Path -Parent $file)
    $part = "$file.$([guid]::NewGuid()).part"
    try {
        Write-Host "Downloading $RelativePath"
        if ($ZipHash) {
            Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile "$part.zip"
            Assert-VoiceFile "$part.zip" $ZipHash
            Add-Type -AssemblyName System.IO.Compression.FileSystem
            $archive = [IO.Compression.ZipFile]::OpenRead("$part.zip")
            try {
                $entry = $archive.GetEntry([IO.Path]::GetFileName($file))
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $part)
            } finally { $archive.Dispose() }
        } else {
            Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $part
        }
        Assert-VoiceFile $part $Hash
        [IO.File]::Move($part, $file)
    } finally {
        Remove-Item -LiteralPath $part,"$part.zip" -Force -ErrorAction SilentlyContinue
    }
}

Install-VoiceFile -RelativePath 'runtime\llama-funasr-sensevoice.exe' `
    -Url 'https://github.com/modelscope/FunASR/releases/download/runtime-llamacpp-v0.2.6/funasr-llamacpp-windows-x64-vulkan.zip' `
    -ZipHash 'debf8007e55011cad06081e7b8a78972f1b8fe672bc324d41e650d68821f6a6a' `
    -Hash '06f4703c3dfc376419516a9618217cbeb5675e6d02ac8e43483558fbdf1047ba'
Install-VoiceFile -RelativePath 'sensevoice-small-gguf\sensevoice-small-q8.gguf' `
    -Url 'https://huggingface.co/FunAudioLLM/SenseVoiceSmall-GGUF/resolve/f024555e448cbcbc6fc2aa79609516a188f44085/sensevoice-small-q8.gguf' `
    -Hash '4ae45c94422de949b387e2e0fb10d7e14e4c42c69db30c3444ecc7d4b844b7c5'
Write-Host "SenseVoiceSmall is ready under $Destination"
