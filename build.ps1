# Windows build. Pure Rust native helper + pure Rust MCP server (zero Node.js / .NET dependency).
[CmdletBinding()]
param([switch]$Offline)
$ErrorActionPreference = 'Stop'
$previousFlags = $env:RUSTFLAGS

function Assert-GshBuildDirectory([string]$Path) {
    if (!(Test-Path -LiteralPath $Path)) {
        New-Item -ItemType Directory -Path $Path | Out-Null
    }
    $item = Get-Item -LiteralPath $Path -Force
    if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        $item.FullName -ne [IO.Path]::GetFullPath($Path)) {
        throw "Unexpected build directory: $Path"
    }
}

function Publish-GshFiles([string]$Source, [string]$Destination, [string[]]$Names) {
    $changes = [Collections.Stack]::new()
    try {
        foreach ($name in $Names) {
            $target = Join-Path $Destination $name
            $file = Join-Path $Source $name
            $backup = "$target.$([guid]::NewGuid().ToString('N')).old"
            $change = @{ Target = $target; File = $file; Backup = $null; Installed = $false }
            if (Test-Path -LiteralPath $target) {
                $item = Get-Item -LiteralPath $target -Force
                if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                    throw "Unexpected publication target: $target"
                }
                # A running executable may allow renaming while denying overwrite.
                [IO.File]::Move($target, $backup)
                $change.Backup = $backup
            }
            $changes.Push($change)
            [IO.File]::Move($file, $target)
            $change.Installed = $true
        }
    } catch {
        foreach ($change in $changes) {
            try {
                if ($change.Installed) { [IO.File]::Move($change.Target, $change.File) }
                if ($change.Backup) { [IO.File]::Move($change.Backup, $change.Target) }
            } catch {
                Write-Warning "Rollback failed for $($change.Target). Backup: $($change.Backup). $_"
            }
        }
        throw
    }
    foreach ($change in $changes) {
        if ($change.Backup) {
            try { [IO.File]::Delete($change.Backup) }
            catch { Write-Warning "Previous file still in use: $($change.Backup)" }
        }
    }
}

Push-Location $PSScriptRoot
try {
    $out = Join-Path $PSScriptRoot 'build\windows'
    $cache = Join-Path $PSScriptRoot 'build\windows-target'
    Assert-GshBuildDirectory (Join-Path $PSScriptRoot 'build')
    Assert-GshBuildDirectory $cache
    Assert-GshBuildDirectory (Join-Path $cache 'release')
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
    $stage = Join-Path $cache "publish-$([guid]::NewGuid().ToString('N'))"
    $package = Join-Path $stage 'package'
    New-Item -ItemType Directory -Path $stage,$package | Out-Null
    Copy-Item -LiteralPath "$cache\release\gsh-windows.exe","$cache\release\gsh-mcp.exe","$cache\release\gsh-av1.exe" -Destination $stage
    Copy-Item -LiteralPath GSH\Docs\Install.md -Destination "$stage\README.md"
    Copy-Item -LiteralPath GSH\Docs\Context.md,GSH\Docs\Windows.md -Destination $stage
    # Only package Windows-compatible manifest entries (exclude macOS-only binaries and cooperation.mjs).
    $manifest = Get-Content -Raw -LiteralPath DSH\visual-context\package.json | ConvertFrom-Json
    $files = @($manifest.files | Where-Object { $_ -notin 'gsh-views','gsh-sketch','cooperation.mjs' })
    foreach ($name in $files) {
        if ($name -notmatch '^[a-zA-Z0-9_][a-zA-Z0-9_.-]*$') { throw "Unexpected plugin file: $name" }
        Copy-Item -LiteralPath "DSH\visual-context\$name" -Destination $package
    }
    Copy-Item -LiteralPath "$stage\gsh-windows.exe" -Destination $package
    $manifest.files = $files + @('gsh-windows.exe')
    [IO.File]::WriteAllText("$package\package.json",($manifest | ConvertTo-Json -Depth 12),[Text.UTF8Encoding]::new($false))
    $entries = @($manifest.files + 'package.json' | ForEach-Object { "package/$_" })
    $plugin = "$($manifest.name)-$($manifest.version)-win32.tgz"
    if ($plugin -notmatch '^dsh-gsh-visual-context-[0-9][a-zA-Z0-9_.-]*-win32\.tgz$') { throw 'Invalid plugin filename' }
    & tar.exe -czf "$stage\$plugin" -C $stage @entries
    if ($LASTEXITCODE -ne 0) { throw 'Plugin packaging failed' }

    $bundle = @('README.md','Context.md','Windows.md','gsh-windows.exe','gsh-mcp.exe','gsh-av1.exe')
    & tar.exe -a -cf "$stage\GSH-Windows.zip" -C $stage @bundle
    if ($LASTEXITCODE -ne 0) { throw 'MCP packaging failed' }
    try {
        Assert-GshBuildDirectory $out
        Publish-GshFiles $stage $out ($bundle + @($plugin,'GSH-Windows.zip'))
    } catch {
        Write-Warning "Publication failed. New portable archive: $stage\GSH-Windows.zip"
        throw
    }
    foreach ($entry in $entries) { [IO.File]::Delete((Join-Path $stage $entry)) }
    [IO.Directory]::Delete($package)
    [IO.Directory]::Delete($stage)
    Write-Output "MCP server: $out\gsh-mcp.exe"
    Write-Output "Portable archive: $out\GSH-Windows.zip"
    Write-Output "Optional DSH plugin: $out\$plugin"
} finally {
    $env:RUSTFLAGS = $previousFlags
    Pop-Location
}
