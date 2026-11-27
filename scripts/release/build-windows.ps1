[CmdletBinding()]
param([string]$Output)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$desktop = Join-Path $repo 'apps/desktop'
$native = Join-Path $desktop 'src-tauri'
$version = (Get-Content -LiteralPath (Join-Path $native 'tauri.conf.json') -Raw | ConvertFrom-Json).version
if (!$Output) {
    $Output = Join-Path $native "target/release/distribution/AI Classroom Companion ${version}_x64-setup.exe"
} else {
    $Output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Output)
}
Push-Location $desktop
try {
    npm run tauri build -- --bundles nsis
    if ($LASTEXITCODE -ne 0) { throw "Tauri build failed with status $LASTEXITCODE." }
    $makensis = Join-Path $env:LOCALAPPDATA 'tauri/NSIS/makensis.exe'
    & (Join-Path $native 'runtime/python.exe') -B (Join-Path $PSScriptRoot 'build-unified.py') `
        --template (Join-Path $native 'target/release/nsis/x64/installer.nsi') --makensis $makensis --output $Output
    if ($LASTEXITCODE -ne 0) { throw "Unified setup build failed with status $LASTEXITCODE." }
    Get-FileHash -LiteralPath $Output -Algorithm SHA256
} finally {
    Pop-Location
}
