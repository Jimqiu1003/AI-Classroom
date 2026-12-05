[CmdletBinding()]
param(
    [string]$Output,
    [switch]$SkipFrontendBuild
)

# 产出：AI-Classroom-Setup-x64.exe + 同名 .sha256
# 只做三件事：跑 Tauri 打包（它负责把文件清单写进 NSIS 模板）、注入安装界面、
# 计算哈希。签名交给 sign-installer.ps1，没有证书就明确报告「未签名」。

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$desktop = Join-Path $repo 'apps/desktop'
$native = Join-Path $desktop 'src-tauri'
$version = (Get-Content -LiteralPath (Join-Path $native 'tauri.conf.json') -Raw | ConvertFrom-Json).version
if (!$Output) {
    $Output = Join-Path $native 'target/release/distribution/AI-Classroom-Setup-x64.exe'
} else {
    $Output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Output)
}

$previousRustFlags = $env:CARGO_ENCODED_RUSTFLAGS
$separator = [string][char]0x1f
[string[]]$flags = if ($null -ne $previousRustFlags) {
    @($previousRustFlags -split $separator | Where-Object { $_ })
} else {
    @($env:RUSTFLAGS -split '\s+' | Where-Object { $_ })
}
# Rust embeds source filenames even in optimized builds. Referring to them by
# origin keeps diagnostics useful without exposing the build machine's paths.
foreach ($source in @(
    @{ Path = $HOME; Label = 'build-home' },
    @{ Path = $env:CARGO_HOME; Label = 'cargo' },
    @{ Path = $env:RUSTUP_HOME; Label = 'rustup' },
    @{ Path = $repo; Label = 'workspace' }
)) {
    if (!$source.Path) { continue }
    $root = [IO.Path]::GetFullPath($source.Path)
    if ($root -eq [IO.Path]::GetPathRoot($root)) { continue }
    $root = $root.TrimEnd('\', '/')
    $flags += "--remap-path-prefix=$root=$($source.Label)"
    $flags += "--remap-path-prefix=$($root.Replace('\', '/'))=$($source.Label)"
}
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join $separator

Push-Location $desktop
try {
    if ($SkipFrontendBuild) {
        $env:TAURI_SKIP_DEV_SERVER = '1'
    }
    npm run tauri build -- --bundles nsis
    if ($LASTEXITCODE -ne 0) { throw "Tauri build failed with status $LASTEXITCODE." }

    $makensis = Join-Path $env:LOCALAPPDATA 'tauri/NSIS/makensis.exe'
    if (!(Test-Path -LiteralPath $makensis)) { throw "makensis not found at $makensis." }
    $template = Join-Path $native 'target/release/nsis/x64/installer.nsi'
    if (!(Test-Path -LiteralPath $template)) {
        throw "Tauri did not generate the NSIS template at $template."
    }

    & (Join-Path $native 'runtime/python.exe') -B (Join-Path $PSScriptRoot 'build-unified.py') `
        --template $template --makensis $makensis --output $Output
    if ($LASTEXITCODE -ne 0) { throw "Unified setup build failed with status $LASTEXITCODE." }

    $signature = & (Join-Path $PSScriptRoot 'sign-installer.ps1') `
        -File (Join-Path $native 'target/release/classroom-companion.exe')
    $setupSignature = & (Join-Path $PSScriptRoot 'sign-installer.ps1') -File $Output

    $hash = (Get-FileHash -LiteralPath $Output -Algorithm SHA256).Hash
    $item = Get-Item -LiteralPath $Output
    $sidecar = "$Output.sha256"
    # 格式与 Linux 侧 sha256sum -c 兼容：<hash>  <文件名>
    [IO.File]::WriteAllText(
        $sidecar,
        ("{0}  {1}{2}" -f $hash, $item.Name, [Environment]::NewLine),
        (New-Object Text.UTF8Encoding($false))
    )

    Write-Output ("version   {0}" -f $version)
    Write-Output ("setup     {0}" -f $item.FullName)
    Write-Output ("bytes     {0} ({1:N2} MiB)" -f $item.Length, ($item.Length / 1MB))
    Write-Output ("sha256    {0}" -f $hash)
    Write-Output ("sidecar   {0}" -f $sidecar)
    Write-Output ("app-exe   {0}" -f $signature)
    Write-Output ("setup-sig {0}" -f $setupSignature)
    [pscustomobject]@{
        Version = $version
        Path = $item.FullName
        Bytes = $item.Length
        Sha256 = $hash
        Sidecar = $sidecar
        AppSignature = $signature
        SetupSignature = $setupSignature
    }
} finally {
    Pop-Location
    $env:CARGO_ENCODED_RUSTFLAGS = $previousRustFlags
}
