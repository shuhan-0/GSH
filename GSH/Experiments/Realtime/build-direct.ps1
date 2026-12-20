# Windows x64 LLVM-MinGW. Keep the headers and the Vulkan runtime on b13368.
param([string]$Compiler='clang++.exe',[string]$Runtime=$env:GSH_LLAMA_DIR)
$ErrorActionPreference='Stop'
if (!$Runtime) { $Runtime=Join-Path $PSScriptRoot '..\..\..\build\llama-b13368' }
$Runtime=(Resolve-Path -LiteralPath $Runtime).Path
$include=Join-Path $Runtime 'include'
$null=New-Item -ItemType Directory -Force -Path $include
$clang=(Get-Command $Compiler -CommandType Application | Select-Object -First 1).Source
$libs=foreach ($name in 'llama.dll','mtmd.dll','ggml.dll','ggml-base.dll') {
    (Resolve-Path -LiteralPath (Join-Path $Runtime $name)).Path
}
$headers=@{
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
    $file=Join-Path $include ([IO.Path]::GetFileName($entry.Key))
    if (!(Test-Path -LiteralPath $file -PathType Leaf)) {
        Invoke-WebRequest -UseBasicParsing -Uri "https://raw.githubusercontent.com/ggml-org/llama.cpp/b13368/$($entry.Key)" -OutFile $file
    }
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash -ne $entry.Value) {
        throw "Unexpected llama.cpp b13368 header contents in $file"
    }
}
$output=Join-Path $Runtime 'gsh-decode.exe'
& $clang -std=c++17 -O2 -static -I $include (Join-Path $PSScriptRoot 'direct.cpp') @libs -o $output
if ($LASTEXITCODE) { throw "Compilation failed with exit code $LASTEXITCODE" }
Write-Output $output
