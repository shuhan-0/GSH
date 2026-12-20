# Windows build. Does not install a plugin or touch the macOS release.
[CmdletBinding()]
param([switch]$Offline)
$ErrorActionPreference = 'Stop'
$previousFlags = $env:RUSTFLAGS
Push-Location $PSScriptRoot
try {
    $out = Join-Path $PSScriptRoot 'build\windows'
    $cache = Join-Path $PSScriptRoot 'build\windows-target'
    $shared = Join-Path $out 'DSH\visual-context'
    $server = Join-Path $out 'GSH'
    $package = Join-Path $cache 'package'
    New-Item -ItemType Directory -Force -Path $shared,$server,$package | Out-Null
    if ((rustc -vV) -match '^host: .*windows-gnu$') {
        # Also works with LLVM-MinGW, which uses compiler-rt instead of libgcc.
        $env:RUSTFLAGS = "$previousFlags -C link-self-contained=yes".Trim()
    }
    # Omit the local Cargo cache / profile from embedded panic locations.
    if ($env:USERPROFILE -and $env:USERPROFILE -notmatch '\s') {
        $env:RUSTFLAGS = "$env:RUSTFLAGS --remap-path-prefix=$env:USERPROFILE=/user".Trim()
    }
    $flags = @('build','--release','--locked','--manifest-path','GSH\Windows\Cargo.toml','--target-dir',$cache)
    if ($Offline) { $flags += '--offline' }
    & cargo @flags
    if ($LASTEXITCODE -ne 0) { throw 'Windows native build failed' }
    Copy-Item -LiteralPath "$cache\release\gsh-windows.exe" -Destination $out
    $csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
    & $csc /nologo /target:exe /optimize+ /nowarn:0649 /r:System.Web.Extensions.dll "/out:$shared\gsh-render.exe" GSH\Windows\Render.cs
    if ($LASTEXITCODE -ne 0) { throw 'Renderer build failed' }
    Copy-Item -LiteralPath GSH\client.mjs,GSH\mcp.mjs,GSH\presets.mjs -Destination $server
    New-Item -ItemType Directory -Force -Path "$server\Presets" | Out-Null
    Copy-Item -LiteralPath GSH\Presets\core.gsh.json,GSH\Presets\ui.gsh.json -Destination "$server\Presets"
    Copy-Item -LiteralPath GSH\Docs\Install.md -Destination "$out\README.md"
    $modules = @('chromium','discovery','hand','program','views','tail','sketch','win32')
    foreach ($module in $modules) {
        Copy-Item -LiteralPath "DSH\visual-context\$module.mjs" -Destination $shared
    }
    # Only package manifest entries. Never ship the Mac binaries or a stale staging directory.
    $manifest = Get-Content -Raw -LiteralPath DSH\visual-context\package.json | ConvertFrom-Json
    $files = @($manifest.files | Where-Object { $_ -notin 'gsh-views','gsh-sketch' })
    foreach ($name in $files) {
        Copy-Item -LiteralPath "DSH\visual-context\$name" -Destination $package
    }
    Copy-Item -LiteralPath "$out\gsh-windows.exe","$shared\gsh-render.exe" -Destination $package
    $manifest.files = $files + @('gsh-windows.exe','gsh-render.exe')
    [IO.File]::WriteAllText("$package\package.json",($manifest | ConvertTo-Json -Depth 12),[Text.UTF8Encoding]::new($false))
    $entries = @($manifest.files + 'package.json' | ForEach-Object { "package/$_" })
    $plugin = Join-Path $out "$($manifest.name)-$($manifest.version)-win32.tgz"
    & tar.exe -czf $plugin -C $cache @entries
    if ($LASTEXITCODE -ne 0) { throw 'Plugin packaging failed' }

    $bundle = @('README.md','GSH/client.mjs','GSH/mcp.mjs','GSH/presets.mjs','GSH/Presets/core.gsh.json','GSH/Presets/ui.gsh.json','gsh-windows.exe','DSH/visual-context/gsh-render.exe')
    $bundle += @($modules | ForEach-Object { "DSH/visual-context/$_.mjs" })
    & tar.exe -a -cf "$out\GSH-Windows.zip" -C $out @bundle
    if ($LASTEXITCODE -ne 0) { throw 'MCP packaging failed' }
    Write-Output "MCP server: $server\mcp.mjs"
    Write-Output "Portable archive: $out\GSH-Windows.zip"
    Write-Output "Optional DSH plugin: $plugin"
} finally {
    $env:RUSTFLAGS = $previousFlags
    Pop-Location
}
