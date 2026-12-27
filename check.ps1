# By default, do not create windows or sample a desktop.
[CmdletBinding()]
param([switch]$Live, [switch]$Offline, [string]$WebView2Sdk, [switch]$CoreOnly)
$ErrorActionPreference = 'Stop'
$oldHome = $env:GSH_HOME
$oldSdk = $env:WEBVIEW2_SDK
$oldFlags = $env:RUSTFLAGS
$oldMcpBin = $env:GSH_MCP_BIN
$oldAnimations = $env:GSH_ANIMATIONS
if (!$CoreOnly -or $Live) {
    $nodeBin = (Get-Command node.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
    if (!$nodeBin -and (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'build\GSH-Local\runtime\node.exe') -ErrorAction SilentlyContinue)) { $nodeBin = Join-Path $PSScriptRoot 'build\GSH-Local\runtime\node.exe' }
    if (!$nodeBin -and (Test-Path -LiteralPath "$env:LOCALAPPDATA\GSH\node.exe" -ErrorAction SilentlyContinue)) { $nodeBin = "$env:LOCALAPPDATA\GSH\node.exe" }
    if (!$nodeBin -and (Test-Path -LiteralPath 'C:\Program Files\nodejs\node.exe' -ErrorAction SilentlyContinue)) { $nodeBin = 'C:\Program Files\nodejs\node.exe' }
    if (!$nodeBin) { throw 'Node.js 22+ required' }
}
function Invoke-GshCheck([string[]]$NodeArgs) {
    & $nodeBin @NodeArgs
    if ($LASTEXITCODE -ne 0) { throw "Failed: node $NodeArgs" }
}
Push-Location $PSScriptRoot
try {
    if (!$CoreOnly) {
        $out = Join-Path $PSScriptRoot 'build\windows'
        if (!(Test-Path -LiteralPath "$out\gsh-windows.exe") -or !(Test-Path -LiteralPath "$out\gsh-mcp.exe")) { throw 'Run .\build.ps1 first' }
        $env:GSH_HOME = $out
        Push-Location DSH\visual-context
        try {
            foreach ($name in 'cooperation','listener','program','program-native','report','hand','feedback','discovery','launch','desktop','views') {
                Invoke-GshCheck @("$name-test.mjs")
            }
        } finally { Pop-Location }
    }
    if ((rustc -vV) -match '^host: .*windows-gnu$') {
        $env:RUSTFLAGS = "$oldFlags -C link-self-contained=yes".Trim()
    }
    $cache = Join-Path $PSScriptRoot 'build\windows-target'
    $cargoArgs = @('test', '--target-dir', $cache)
    if ($Offline) { $cargoArgs += '--offline' }
    & cargo @cargoArgs --manifest-path GSH\Windows\Cargo.toml
    if ($LASTEXITCODE -ne 0) { throw 'GSH/Windows Rust tests failed' }
    & cargo @cargoArgs --manifest-path GSH\core-rs\Cargo.toml
    if ($LASTEXITCODE -ne 0) { throw 'GSH/core-rs Rust tests failed' }
    if (!$CoreOnly) {
        & cargo @cargoArgs --manifest-path GSH\Local\engine-rs\Cargo.toml
        if ($LASTEXITCODE -ne 0) { throw 'GSH/Local/engine-rs Rust tests failed' }
        & cargo @cargoArgs --manifest-path GSH\Local\Cargo.toml
        if ($LASTEXITCODE -ne 0) { throw 'GSH/Local Rust tests failed' }
    }
    if ($Live -or (!$CoreOnly -and $WebView2Sdk)) {
        $csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
        & $csc /nologo /target:exe /out:build\windows-receiver.exe GSH\Tests\WindowsFixture.cs
        if ($LASTEXITCODE -ne 0) { throw 'Receiver build failed' }
        if ($CoreOnly) {
            # Exercise the same source revision as the preceding unit tests.
            $releaseArgs = @('build', '--release', '--locked', '--target-dir', $cache)
            if ($Offline) { $releaseArgs += '--offline' }
            foreach ($crate in 'GSH\Windows\Cargo.toml','GSH\core-rs\Cargo.toml') {
                & cargo @releaseArgs --manifest-path $crate
                if ($LASTEXITCODE -ne 0) { throw "Release build failed for $crate" }
            }
            $env:GSH_HOME = Join-Path $cache 'release'
            $env:GSH_MCP_BIN = Join-Path $env:GSH_HOME 'gsh-mcp.exe'
            $env:GSH_ANIMATIONS = '0'
            Invoke-GshCheck @('GSH\Tests\windows.mjs','--input-only')
            Invoke-GshCheck @('GSH\Tests\input-windows.mjs')
            $env:GSH_ANIMATIONS = $null
            Invoke-GshCheck @('GSH\Tests\windows.mjs','--animation-check')
            Invoke-GshCheck @('GSH\Tests\page-input.mjs')
            return
        }
        $env:GSH_HOME = $null
        Invoke-GshCheck @('GSH\Tests\windows.mjs')
        Invoke-GshCheck @('GSH\Tests\input-windows.mjs')
        Invoke-GshCheck @('DSH\visual-context\discovery-live-test.mjs','--listen','--switch')
    }
    if (!$CoreOnly -and $WebView2Sdk) {
        $env:WEBVIEW2_SDK = (Resolve-Path -LiteralPath $WebView2Sdk).Path
        & $csc /nologo /target:exe /define:WEBVIEW "/reference:$WebView2Sdk\Microsoft.Web.WebView2.Core.dll" "/reference:$WebView2Sdk\Microsoft.Web.WebView2.WinForms.dll" /out:build\webview-receiver.exe GSH\Tests\WindowsFixture.cs
        if ($LASTEXITCODE -ne 0) { throw 'WebView2 receiver build failed' }
        Invoke-GshCheck @('GSH\Tests\windows.mjs','--webview')
    }
} finally {
    $env:GSH_MCP_BIN = $oldMcpBin
    $env:GSH_ANIMATIONS = $oldAnimations
    $env:GSH_HOME = $oldHome
    $env:WEBVIEW2_SDK = $oldSdk
    $env:RUSTFLAGS = $oldFlags
    Pop-Location
}
