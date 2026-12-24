# Windows build. Pure Rust native helper + pure Rust MCP server (zero Node.js / .NET dependency).
[CmdletBinding()]
param([switch]$Offline)
$ErrorActionPreference = 'Stop'
$previousFlags = $env:RUSTFLAGS
Push-Location $PSScriptRoot
try {
    $out = Join-Path $PSScriptRoot 'build\windows'
    $cache = Join-Path $PSScriptRoot 'build\windows-target'
    $package = Join-Path $cache 'package'
    if (Test-Path -LiteralPath $out) { Remove-Item -LiteralPath $out -Recurse -Force }
    if (Test-Path -LiteralPath $package) { Remove-Item -LiteralPath $package -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $out,$package | Out-Null
    if ((rustc -vV) -match '^host: .*windows-gnu$') {
        $env:RUSTFLAGS = "$previousFlags -C link-self-contained=yes".Trim()
    }
    if ($env:USERPROFILE -and $env:USERPROFILE -notmatch '\s') {
        $env:RUSTFLAGS = "$env:RUSTFLAGS --remap-path-prefix=$env:USERPROFILE=/user".Trim()
    }
    $flags = @('build','--release','--locked','--manifest-path','GSH\Windows\Cargo.toml','--target-dir',$cache)
    if ($Offline) { $flags += '--offline' }
    & cargo @flags
    if ($LASTEXITCODE -ne 0) { throw 'Windows native build failed' }
    $mcpFlags = @('build','--release','--locked','--manifest-path','GSH\core-rs\Cargo.toml','--target-dir',$cache)
    if ($Offline) { $mcpFlags += '--offline' }
    & cargo @mcpFlags
    if ($LASTEXITCODE -ne 0) { throw 'Windows MCP server build failed' }
    Copy-Item -LiteralPath "$cache\release\gsh-windows.exe" -Destination $out
    Copy-Item -LiteralPath "$cache\release\gsh-mcp.exe" -Destination $out
    Copy-Item -LiteralPath GSH\Docs\Install.md -Destination "$out\README.md"
    Copy-Item -LiteralPath GSH\Docs\Context.md -Destination $out
    # Only package Windows-compatible manifest entries (exclude macOS-only binaries and cooperation.mjs).
    $manifest = Get-Content -Raw -LiteralPath DSH\visual-context\package.json | ConvertFrom-Json
    $files = @($manifest.files | Where-Object { $_ -notin 'gsh-views','gsh-sketch','cooperation.mjs' })
    foreach ($name in $files) {
        Copy-Item -LiteralPath "DSH\visual-context\$name" -Destination $package
    }
    Copy-Item -LiteralPath "$out\gsh-windows.exe" -Destination $package
    $manifest.files = $files + @('gsh-windows.exe')
    [IO.File]::WriteAllText("$package\package.json",($manifest | ConvertTo-Json -Depth 12),[Text.UTF8Encoding]::new($false))
    $entries = @($manifest.files + 'package.json' | ForEach-Object { "package/$_" })
    $plugin = Join-Path $out "$($manifest.name)-$($manifest.version)-win32.tgz"
    & tar.exe -czf $plugin -C $cache @entries
    if ($LASTEXITCODE -ne 0) { throw 'Plugin packaging failed' }

    $bundle = @('README.md','Context.md','gsh-mcp.exe','gsh-windows.exe')
    & tar.exe -a -cf "$out\GSH-Windows.zip" -C $out @bundle
    if ($LASTEXITCODE -ne 0) { throw 'MCP packaging failed' }
    Write-Output "MCP server: $out\gsh-mcp.exe"
    Write-Output "Portable archive: $out\GSH-Windows.zip"
    Write-Output "Optional DSH plugin: $plugin"
} finally {
    $env:RUSTFLAGS = $previousFlags
    Pop-Location
}
