# 版本一致性校验
#
# 依据 docs/architecture/storage-versioning-2.1.md §5：
# 四个产品版本文件必须完全相等，WORKER_VERSION 必须符合语义化格式，
# 打 tag 的构建里 tag 必须等于 "v" + 产品版本。
#
# 它拦的是"格式漂移"——2.0.0-rc.2 与 2.0.0rc2 这类不一致已经发生过两次。

$ErrorActionPreference = 'Stop'

$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$failures = @()
$notes = @()

function Get-JsonVersion([string]$relative) {
    $path = Join-Path $root $relative
    if (-not (Test-Path -LiteralPath $path)) { return $null }
    $raw = Get-Content -LiteralPath $path -Raw
    $match = [regex]::Match($raw, '"version"\s*:\s*"([^"]+)"')
    if (-not $match.Success) { return $null }
    return $match.Groups[1].Value
}

function Get-TomlVersion([string]$relative) {
    $path = Join-Path $root $relative
    if (-not (Test-Path -LiteralPath $path)) { return $null }
    $raw = Get-Content -LiteralPath $path -Raw
    # [package] 段的 version 在行首；依赖项里的 version 前面有包名，不会命中
    $match = [regex]::Match($raw, '(?m)^version\s*=\s*"([^"]+)"')
    if (-not $match.Success) { return $null }
    return $match.Groups[1].Value
}

# ---- 产品版本 ----
$productFiles = [ordered]@{
    'apps/desktop/package.json'              = Get-JsonVersion 'apps/desktop/package.json'
    'apps/desktop/src-tauri/tauri.conf.json' = Get-JsonVersion 'apps/desktop/src-tauri/tauri.conf.json'
    'apps/desktop/src-tauri/Cargo.toml'      = Get-TomlVersion 'apps/desktop/src-tauri/Cargo.toml'
    'crates/storage/Cargo.toml'              = Get-TomlVersion 'crates/storage/Cargo.toml'
    'workers/ai/pyproject.toml'              = Get-TomlVersion 'workers/ai/pyproject.toml'
}

foreach ($kv in $productFiles.GetEnumerator()) {
    if ([string]::IsNullOrWhiteSpace($kv.Value)) {
        $failures += "读不到版本：$($kv.Key)"
    }
}

$values = @($productFiles.Values | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
$distinct = @($values | Sort-Object -Unique)

if ($distinct.Count -eq 1) {
    $notes += "产品版本：$($distinct[0])"
} elseif ($distinct.Count -gt 1) {
    $detail = ($productFiles.GetEnumerator() | ForEach-Object { "  $($_.Key) = $($_.Value)" }) -join "`n"
    $failures += "四个产品版本不一致：`n$detail"
}

$productVersion = if ($distinct.Count -eq 1) { $distinct[0] } else { $null }

# ---- worker 版本 ----
$workerPath = Join-Path $root 'workers/ai/worker.py'
if (Test-Path -LiteralPath $workerPath) {
    $raw = Get-Content -LiteralPath $workerPath -Raw
    $match = [regex]::Match($raw, 'WORKER_VERSION\s*=\s*"([^"]+)"')
    if (-not $match.Success) {
        $failures += 'worker.py 里没有 WORKER_VERSION'
    } else {
        $worker = $match.Groups[1].Value
        if ($worker -notmatch '^\d+\.\d+\.\d+(-rc\.\d+)?$') {
            $failures += "WORKER_VERSION 格式不合规：'$worker'（应形如 2.1.0-rc.1）"
        }
        if ($productVersion -and $worker -ne $productVersion) {
            $failures += "WORKER_VERSION='$worker' 与产品版本 '$productVersion' 不一致"
        }
        $notes += "worker 版本：$worker"
    }
} else {
    $failures += '缺少 workers/ai/worker.py'
}

# ---- 其余版本轴（只确认存在，不校验值）----
$schemaPath = Join-Path $root 'crates/storage/src/schema.rs'
if (Test-Path -LiteralPath $schemaPath) {
    $m = [regex]::Match((Get-Content -LiteralPath $schemaPath -Raw), 'SCHEMA_VERSION\s*:\s*u32\s*=\s*(\d+)')
    if ($m.Success) { $notes += "Schema 版本：$($m.Groups[1].Value)" }
    else { $failures += 'schema.rs 里找不到 SCHEMA_VERSION' }
}

if (Test-Path -LiteralPath $workerPath) {
    $m = [regex]::Match((Get-Content -LiteralPath $workerPath -Raw), 'IPC_VERSION\s*=\s*(\d+)')
    if ($m.Success) { $notes += "IPC 版本：$($m.Groups[1].Value)" }
}

$layoutPath = Join-Path $root 'docs/architecture/schema-2.1.sql'
if (Test-Path -LiteralPath $layoutPath) {
    $m = [regex]::Match((Get-Content -LiteralPath $layoutPath -Raw), "storage\.layout_version',\s*'(\d+)'")
    if ($m.Success) { $notes += "布局版本（草案）：$($m.Groups[1].Value)" }
}

# ---- Git tag（仅在恰好停在 tag 上时）----
$tag = git -C $root describe --tags --exact-match 2>$null
if ($LASTEXITCODE -eq 0 -and $tag -and $productVersion) {
    $expected = "v$productVersion"
    if ($tag -ne $expected) {
        $failures += "当前 commit 的 tag '$tag' 与产品版本不符（应为 '$expected'）"
    } else {
        $notes += "Git tag：$tag"
    }
}

# ---- 输出 ----
Write-Host '版本一致性校验' -ForegroundColor Cyan
foreach ($n in $notes) { Write-Host "  $n" }

if ($failures.Count -gt 0) {
    Write-Host ''
    foreach ($f in $failures) { Write-Host "  ✗ $f" -ForegroundColor Red }
    Write-Host ''
    Write-Host "校验失败：$($failures.Count) 项" -ForegroundColor Red
    exit 1
}

Write-Host ''
Write-Host '校验通过' -ForegroundColor Green
exit 0
