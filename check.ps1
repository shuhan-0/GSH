# By default, do not create windows or sample a desktop.
[CmdletBinding()]
param([switch]$Live, [string]$WebView2Sdk)
$ErrorActionPreference = 'Stop'
$oldHome = $env:GSH_HOME
$oldSdk = $env:WEBVIEW2_SDK
function Invoke-GshCheck([string[]]$NodeArgs) {
    & node @NodeArgs
    if ($LASTEXITCODE -ne 0) { throw "Failed: node $NodeArgs" }
}
Push-Location $PSScriptRoot
try {
    $out = Join-Path $PSScriptRoot 'build\windows'
    if (!(Test-Path -LiteralPath "$out\gsh-windows.exe")) { throw 'Run .\build.ps1 first' }
    $env:GSH_HOME = $out
    Push-Location DSH\visual-context
    try {
        foreach ($name in 'cooperation','listener','program','program-native','report','hand','feedback','discovery','launch','desktop','views') {
            Invoke-GshCheck @("$name-test.mjs")
        }
    } finally { Pop-Location }
    Invoke-GshCheck @('--check',"$out\GSH\mcp.mjs")
    Invoke-GshCheck @('--test','GSH/Experiments/Realtime/context.test.mjs','GSH/Experiments/Realtime/agent.test.mjs')
    if ($Live -or $WebView2Sdk) {
        $csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
        & $csc /nologo /target:exe /out:build\windows-receiver.exe GSH\Tests\WindowsFixture.cs
        if ($LASTEXITCODE -ne 0) { throw 'Receiver build failed' }
        # Let the portable package resolve its own binaries.
        $env:GSH_HOME = $null
        Invoke-GshCheck @('GSH\Tests\windows.mjs')
        Invoke-GshCheck @('DSH\visual-context\discovery-live-test.mjs','--listen','--switch')
    }
    if ($WebView2Sdk) {
        $env:WEBVIEW2_SDK = (Resolve-Path -LiteralPath $WebView2Sdk).Path
        & $csc /nologo /target:exe /define:WEBVIEW "/reference:$WebView2Sdk\Microsoft.Web.WebView2.Core.dll" "/reference:$WebView2Sdk\Microsoft.Web.WebView2.WinForms.dll" /out:build\webview-receiver.exe GSH\Tests\WindowsFixture.cs
        if ($LASTEXITCODE -ne 0) { throw 'WebView2 receiver build failed' }
        Invoke-GshCheck @('GSH\Tests\windows.mjs','--webview')
    }
} finally {
    $env:GSH_HOME = $oldHome
    $env:WEBVIEW2_SDK = $oldSdk
    Pop-Location
}
