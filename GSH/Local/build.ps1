# Build the x64 Rust desktop application separately from the model-free GSH MCP.
[CmdletBinding()]
param([switch]$Offline,[switch]$SkipDecoder,[switch]$NoZip,[string]$Compiler='clang++.exe')
$ErrorActionPreference = 'Stop'
$project = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
$build = Join-Path $project 'build'
$deps = Join-Path $build 'app-deps'
$out = Join-Path $build 'GSH-Local'
$runtime = Join-Path $out 'runtime'
$llama = Join-Path $build 'llama-b13368'
$llamaOut = Join-Path $runtime 'build\llama-b13368'

$null = New-Item -ItemType Directory -Force -Path $deps

function Get-GshDependency([string]$Name,[string]$Url) {
    $file = Join-Path $deps $Name
    if (!(Test-Path -LiteralPath $file -PathType Leaf)) {
        if ($Offline) { throw "Missing $file" }
        Invoke-WebRequest -Uri $Url -OutFile $file -UseBasicParsing
    }
    return $file
}

function Build-LiveDecoder([string]$RuntimeDir) {
    $RuntimeDir = (Resolve-Path -LiteralPath $RuntimeDir).Path
    $include = Join-Path $RuntimeDir 'include'
    $null = New-Item -ItemType Directory -Force -Path $include
    $clang = (Get-Command $Compiler -CommandType Application | Select-Object -First 1).Source
    $libs = foreach ($name in 'llama.dll','mtmd.dll','ggml.dll','ggml-base.dll') {
        (Resolve-Path -LiteralPath (Join-Path $RuntimeDir $name)).Path
    }
    $headers = @{
        'ggml/include/ggml-alloc.h' = 'D759012AA9A7EC0BC9B23A690D17BB42D56D839B2131D7AC3E65D45F764EAC84'
        'ggml/include/ggml-backend.h' = 'B0068C964884B3DBBB39F9101DFACA0A1397CCA78C993794B959462C9D5AC73A'
        'ggml/include/ggml-cpu.h' = '316279E004CDEB8E6EF78599ACB602BF79A8ABDF897FED9FD1914808C1518C6E'
        'ggml/include/ggml-opt.h' = '3586DE1BC8A934B5C72339E2B6937B0641E8F149B512231E666F67DE0736EEA2'
        'ggml/include/ggml.h' = 'F885EA05C6DA8C85586A59A9754B92E8FC606D7FA7FD7686311E1380CBF4CAC7'
        'ggml/include/gguf.h' = '108CB431B4E2C04E1FF1F1F21A8588A019DA7D1F24CECA610D0D1FF0E24769FA'
        'include/llama.h' = 'E2659BFCC2B84AF14BEBA0839BE386CAC364756E106273A0390DE6C27D84C9B8'
        'tools/mtmd/mtmd-helper.h' = '91A82A1468E3C28DAA5C1D4E77D7BA0564BD09EB121E9F380CE97A63B009F6C3'
        'tools/mtmd/mtmd.h' = '2577E89A2F939BC0691CE7D153A059B74455DECE416B324BDADC0544CA962F24'
    }
    foreach ($entry in $headers.GetEnumerator()) {
        $file = Join-Path $include ([IO.Path]::GetFileName($entry.Key))
        if (!(Test-Path -LiteralPath $file -PathType Leaf)) {
            if ($Offline) { throw "Missing llama.cpp header $file" }
            Invoke-WebRequest -UseBasicParsing -Uri "https://raw.githubusercontent.com/ggml-org/llama.cpp/b13368/$($entry.Key)" -OutFile $file
        }
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash -ne $entry.Value) {
            throw "Unexpected llama.cpp b13368 header contents in $file"
        }
    }
    $output = Join-Path $RuntimeDir 'gsh-live.exe'
    & $clang -std=c++17 -O2 -static -I $include (Join-Path $PSScriptRoot 'live.cpp') @libs -o $output
    if ($LASTEXITCODE) { throw "gsh-live.exe compilation failed with exit code $LASTEXITCODE" }
}

$cache = Join-Path $build 'windows-target'
$originalFlags = $env:RUSTFLAGS
$originalPath = $env:PATH
try {
    if ((rustc -vV) -match '^host: .*windows-gnu$') {
        $env:RUSTFLAGS = "$originalFlags -C link-self-contained=yes".Trim()
        # Rust's bundled dlltool alone lacks the assembler and resource compiler.
        $localCompiler = Join-Path $build 'llvm-mingw-20261117\bin\clang++.exe'
        if ($Compiler -eq 'clang++.exe' -and !(Get-Command windres -ErrorAction SilentlyContinue) -and
            (Test-Path -LiteralPath $localCompiler -PathType Leaf)) {
            $Compiler = $localCompiler
        }
        if ([IO.Path]::IsPathRooted($Compiler)) {
            $env:PATH = "$(Split-Path -Parent $Compiler)$([IO.Path]::PathSeparator)$env:PATH"
        }
    }
    if ($env:USERPROFILE -and $env:USERPROFILE -notmatch '\s') {
        $env:RUSTFLAGS = "$env:RUSTFLAGS --remap-path-prefix=$env:USERPROFILE=/user".Trim()
    }
    $flags = @('build','--release','--locked','--manifest-path',"$PSScriptRoot\Cargo.toml",'--target-dir',$cache)
    if ($Offline) { $flags += '--offline' }
    & cargo @flags
    if ($LASTEXITCODE) { throw 'Rust desktop build failed' }
    if (!$SkipDecoder) { Build-LiveDecoder $llama }
} finally {
    $env:RUSTFLAGS = $originalFlags
    $env:PATH = $originalPath
}

$license = Get-GshDependency 'LICENSE-llama.cpp.txt' 'https://raw.githubusercontent.com/ggml-org/llama.cpp/b13368/LICENSE'
# An existing portable installation can have user-supplied weights in
# models/. Only refresh managed files. ZIP contents use the manifest below.
$null = New-Item -ItemType Directory -Force -Path $out,$runtime,$llamaOut,"$out\voice-lab"
Copy-Item -LiteralPath $license -Destination $runtime
$libraries = @('gsh-live.exe','llama.dll','mtmd.dll','ggml.dll','ggml-base.dll','ggml-vulkan.dll','libomp.dll','LICENSE-LLVM-OpenMP')
$libraries += @(Get-ChildItem -LiteralPath $llama -Filter 'ggml-cpu-*.dll' -File -Name)
function Copy-GshRuntimeFile([string]$Source,[string]$Directory) {
    # Unchanged decoder and helper binaries may be in use by a running task.
    $target = Join-Path $Directory ([IO.Path]::GetFileName($Source))
    if ((Test-Path -LiteralPath $target -PathType Leaf) -and
        (Get-FileHash -LiteralPath $Source).Hash -eq (Get-FileHash -LiteralPath $target).Hash) {
        return
    }
    Copy-Item -LiteralPath $Source -Destination $Directory
}
foreach ($file in $libraries) {
    Copy-GshRuntimeFile "$llama\$file" $llamaOut
}

# Pure-Rust runtime manifest: both `gsh-local-engine` and `gsh-core` are embedded
# directly inside `GSH-Local.exe` (zero Node.js, zero `.mjs`, zero Codex).
Copy-GshRuntimeFile "$build\windows\gsh-windows.exe" $runtime
Copy-Item -LiteralPath "$PSScriptRoot\README.md" -Destination $out
Copy-Item -LiteralPath "$project\GSH-VoiceLab.cmd" -Destination $out
Copy-Item -LiteralPath "$PSScriptRoot\voice-lab\install-sensevoice.ps1","$PSScriptRoot\voice-lab\README.md" -Destination "$out\voice-lab"
$exe = Join-Path $out 'GSH-Local.exe'
Copy-Item -LiteralPath "$cache\release\gsh-local.exe" -Destination $exe
Write-Output $exe

if (!$NoZip) {
    $zip = Join-Path $build 'GSH-Local-win-x64.zip'
    $bundle = @('GSH-Local.exe','GSH-VoiceLab.cmd','README.md','voice-lab/install-sensevoice.ps1','voice-lab/README.md','runtime/LICENSE-llama.cpp.txt','runtime/gsh-windows.exe')
    $bundle += @($libraries | ForEach-Object { "runtime/build/llama-b13368/$_" })
    & tar.exe -a -cf $zip -C $out @bundle
    if ($LASTEXITCODE) { throw 'GSH Local ZIP failed' }
    Write-Output $zip
}
