# 2.3.0 发布前一键验证。
#
# 把能够自动化的检查全部串起来，逐项给出 PASS / FAIL / SKIP，最后汇总并按失败数返回退出码。
# 需要人工判断的部分不在这里——见 docs/architecture/release-manual-tests.md。
#
# 用法：
#   pwsh -NoProfile -File scripts/release/verify-release.ps1
#   pwsh -NoProfile -File scripts/release/verify-release.ps1 -SkipE2E -SkipBuild     # 只跑快检查
#
# 必须在 PowerShell 7 下运行：check-versions.ps1 用了 7 的语法，5.1 会在解析期就报错。

[CmdletBinding()]
param(
    # 跳过 E2E 与槽位测试（它们要启动应用，且要求没有别的实例在跑）
    [switch]$SkipE2E,
    # 跳过 release 构建（约 1 分钟）
    [switch]$SkipBuild,
    # 跳过 npm ci（依赖已装好时）
    [switch]$SkipNpmCi,
    # 期望的 tag；发布前未打 tag 时传空字符串跳过这一项
    [string]$ExpectedTag = ''
)

$ErrorActionPreference = 'Stop'

if ($PSVersionTable.PSVersion.Major -lt 7) {
    throw "需要 PowerShell 7+（当前 $($PSVersionTable.PSVersion)）。check-versions.ps1 在 5.1 下无法解析。"
}

$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$desktop = Join-Path $repo 'apps/desktop'
$native = Join-Path $desktop 'src-tauri'
$release = Join-Path $native 'target/release'
$productVersion = (Get-Content -LiteralPath (Join-Path $native 'tauri.conf.json') -Raw | ConvertFrom-Json).version
$results = [System.Collections.Generic.List[object]]::new()

# 优先复用已加载的开发者环境。普通 PowerShell 通过 Visual Studio 安装器发现 MSVC。
$msvc = [bool]($env:VCToolsInstallDir -and (Get-Command link.exe -CommandType Application -ErrorAction SilentlyContinue))
$msvcPrefix = ''
if (!$msvc) {
    $vswhere = Join-Path ([Environment]::GetFolderPath('ProgramFilesX86')) 'Microsoft Visual Studio/Installer/vswhere.exe'
    if (Test-Path -LiteralPath $vswhere -PathType Leaf) {
        $vcvars = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
            -find 'VC/Auxiliary/Build/vcvars64.bat' | Select-Object -First 1
        if ($vcvars -and (Test-Path -LiteralPath $vcvars -PathType Leaf)) {
            $msvc = $true
            $msvcPrefix = "call `"$vcvars`" >nul 2>&1 && "
        }
    }
}

function Add-Result([string]$name, [string]$status, [string]$detail = '') {
    $results.Add([pscustomobject]@{ Name = $name; Status = $status; Detail = $detail })
    $colour = switch ($status) { 'PASS' { 'Green' } 'FAIL' { 'Red' } default { 'Yellow' } }
    Write-Host ("  [{0}] {1}{2}" -f $status, $name, $(if ($detail) { " — $detail" } else { '' })) -ForegroundColor $colour
}

# 跑一条命令并把退出码翻译成 PASS/FAIL。输出末尾几十行留在 $Detail 里，便于失败时定位。
function Invoke-Step {
    param(
        [string]$Name,
        [string]$Command,
        [string]$WorkDir = $repo,
        [switch]$RequireMsvc
    )
    Write-Host "`n>> $Name" -ForegroundColor Cyan
    if ($RequireMsvc -and -not $msvc) {
        Add-Result $Name 'FAIL' '找不到 vcvars64.bat，cargo 无法链接'
        return $false
    }
    $prefix = if ($RequireMsvc) { $msvcPrefix } else { '' }
    Push-Location $WorkDir
    try {
        $out = cmd /c "$prefix$Command 2>&1"
        $code = $LASTEXITCODE
    } finally {
        Pop-Location
    }
    $tail = ($out | Select-Object -Last 6) -join "`n"
    if ($code -eq 0) {
        Add-Result $Name 'PASS'
        return $true
    }
    Add-Result $Name 'FAIL' "退出码 $code`n$tail"
    return $false
}

Write-Host "AI Classroom 发布验证 — 仓库 $repo" -ForegroundColor White

# ---------------------------------------------------------------- 1. 环境
Write-Host "`n=== 1. 环境 ===" -ForegroundColor White

$branch = (& git -C $repo rev-parse --abbrev-ref HEAD).Trim()
$dirty = (& git -C $repo status --porcelain=v1 | Measure-Object).Count
Add-Result '分支' 'INFO' "$branch，$dirty 个未提交改动"

# E2E 与槽位测试都要启动自己的实例；已经有一个在跑时 single_instance 会让它直接退出，
# 测试会以为应用"打不开"。
$running = @(Get-Process -Name classroom-companion -ErrorAction SilentlyContinue)
if ($running.Count -gt 0) {
    Add-Result '无运行实例' 'FAIL' "有 $($running.Count) 个 classroom-companion 在跑（PID $($running.Id -join ',')），先关掉"
    $canRunE2E = $false
} else {
    Add-Result '无运行实例' 'PASS'
    $canRunE2E = $true
}

# ---------------------------------------------------------------- 2. 版本一致性
Write-Host "`n=== 2. 版本一致性 ===" -ForegroundColor White

$versionScript = Join-Path $PSScriptRoot 'check-versions.ps1'
$versionOut = & $versionScript 2>&1
$versionCode = $LASTEXITCODE
$versionText = $versionOut -join "`n"
# 未打 tag 是发布前的正常状态，不当作失败。
# $versionOut 里每一条失败都以 ✗ 开头。发布前还没打 tag 是正常状态：
# 只要**所有**失败行都在说 tag，版本文件本身就是一致的。
# 不靠 ✗ 判断：那个符号受控制台代码页影响，登不上就当没有，会误判成通过。
# 只看**具体的**失败描述，不看汇总行「校验失败：1 项」，也不靠 ✗ 符号
# （那个符号受控制台代码页影响）。发布前没打 tag 是正常状态：只要没有一条
# 失败在说"版本不一致"，版本文件本身就是一致的。
$productMismatch = @($versionOut | Where-Object {
    $_ -match '不一致|与产品版本不符' -and $_ -notmatch 'tag'
}).Count -gt 0
if ($versionCode -eq 0) {
    Add-Result '五个版本文件一致' 'PASS'
} elseif (-not $productMismatch) {
    Add-Result '五个版本文件一致' 'PASS' '除 tag 外一致（tag 在发布时打）'
} else {
    Add-Result '五个版本文件一致' 'FAIL' (($versionOut | Select-Object -Last 10) -join "`n")
}

# ---------------------------------------------------------------- 3. 编译零警告
Write-Host "`n=== 3. 编译 ===" -ForegroundColor White

$warnPattern = '^warning:'
foreach ($crate in @(
    @{ Name = 'desktop'; Path = 'apps/desktop/src-tauri/Cargo.toml' },
    @{ Name = 'storage'; Path = 'crates/storage/Cargo.toml' }
)) {
    if (!$msvc) {
        Add-Result "$($crate.Name) 编译" 'FAIL' '未发现 Visual Studio C++ 编译工具'
        continue
    }
    Push-Location $repo
    try {
        $out = cmd /c "${msvcPrefix}cargo check --manifest-path $($crate.Path) --all-targets 2>&1"
        $code = $LASTEXITCODE
    } finally {
        Pop-Location
    }
    $warnings = @($out | Where-Object { $_ -match $warnPattern })
    if ($code -ne 0) {
        Add-Result "$($crate.Name) 编译" 'FAIL' (($out | Select-Object -Last 8) -join "`n")
    } elseif ($warnings.Count -gt 0) {
        Add-Result "$($crate.Name) 编译" 'FAIL' "$($warnings.Count) 条警告：`n$($warnings -join "`n")"
    } else {
        Add-Result "$($crate.Name) 编译" 'PASS' '零警告'
    }
}

# ---------------------------------------------------------------- 4. 自动化测试
Write-Host "`n=== 4. 测试 ===" -ForegroundColor White

$null = Invoke-Step 'Rust 桌面测试' `
    'cargo test --locked --manifest-path apps/desktop/src-tauri/Cargo.toml --bins --tests' -RequireMsvc
$null = Invoke-Step 'Rust 存储测试' `
    'cargo test --manifest-path crates/storage/Cargo.toml' -RequireMsvc
$null = Invoke-Step 'Python 测试' 'python -m unittest discover -s tests/integration'

# ---------------------------------------------------------------- 5. 前端
Write-Host "`n=== 5. 前端 ===" -ForegroundColor White

if (-not $SkipNpmCi) {
    $null = Invoke-Step 'npm ci' 'npm ci' -WorkDir $desktop
}
$null = Invoke-Step 'TypeScript 类型检查' 'npx tsc --noEmit -p tsconfig.json' -WorkDir $desktop
$null = Invoke-Step '前端构建' 'npm run build' -WorkDir $desktop

# 安装界面靠替换 Tauri 生成的 NSIS 模板实现，锚点漂移不会让构建失败、只会产出
# 一个界面残缺的安装包。这些用例把每条锚点钉住，跑在构建之前。
$null = Invoke-Step '源码路径回归' 'python -m unittest discover -s tests/release -p test_portable_paths.py -k shipped' -WorkDir $repo

# ---------------------------------------------------------------- 6. Release 构建
Write-Host "`n=== 6. Release 构建 ===" -ForegroundColor White

$exe = Join-Path $release 'classroom-companion.exe'
$distribution = Join-Path $release 'distribution/AI-Classroom-Setup-x64.exe'
if ($SkipBuild) {
    Add-Result 'Release 构建' 'SKIP' '按参数跳过'
    Add-Result '安装包构建' 'SKIP' '按参数跳过'
} else {
    if (Test-Path -LiteralPath $distribution) { Remove-Item -LiteralPath $distribution -Force }
    $built = Invoke-Step 'Release 与安装包构建' 'pwsh -NoProfile -File scripts/release/build-windows.ps1' -RequireMsvc
    if ($built) {
        $null = Invoke-Step '安装器模板和产物路径回归' 'python -m unittest discover -s tests/release'
    }
}

# ---------------------------------------------------------------- 7. E2E 与槽位
Write-Host "`n=== 7. 端到端 ===" -ForegroundColor White

if ($SkipE2E) {
    Add-Result 'E2E（18 场景）' 'SKIP' '按参数跳过'
    Add-Result '槽位测试' 'SKIP' '按参数跳过'
} elseif (-not $canRunE2E) {
    Add-Result 'E2E（18 场景）' 'SKIP' '有实例在跑，无法启动自己的'
    Add-Result '槽位测试' 'SKIP' '同上'
} elseif (-not (Test-Path -LiteralPath $exe)) {
    Add-Result 'E2E（18 场景）' 'FAIL' '没有 release 产物，先跑构建'
    Add-Result '槽位测试' 'FAIL' '同上'
} else {
    $null = Invoke-Step 'E2E（18 场景）' 'node tests/e2e/desktop.mjs'

    # 槽位测试本身是 PowerShell 脚本，走 cmd 会因为 "." 不是可执行文件而失败。
    Write-Host "`n>> 槽位测试" -ForegroundColor Cyan
    $slotOut = & pwsh -NoProfile -File (Join-Path $repo 'tests/integration/update-slots.ps1') `
        -BuildDirectory $release 2>&1
    if ($LASTEXITCODE -eq 0) {
        Add-Result '槽位测试' 'PASS'
    } else {
        Add-Result '槽位测试' 'FAIL' "退出码 $LASTEXITCODE`n$((($slotOut | Select-Object -Last 8) -join "`n"))"
    }
}

# ---------------------------------------------------------------- 8. 产物
Write-Host "`n=== 8. 产物 ===" -ForegroundColor White

if (-not (Test-Path -LiteralPath $exe)) {
    Add-Result '可执行文件' 'FAIL' "找不到 $exe"
} else {
    $size = [math]::Round((Get-Item $exe).Length / 1MB, 2)
    Add-Result '可执行文件' 'PASS' "$size MiB"

    # bundle/nsis 里会累积历史版本的安装包。只认当前版本号的，别把 2.1.0 的包当成
    # 这次构建的产物——那是最容易误发的一次错误。
    $allSetups = @(Get-ChildItem (Join-Path $release 'bundle/nsis') -Filter '*.exe' -ErrorAction SilentlyContinue)
    $currentSetups = @($allSetups | Where-Object { $_.Name -match [regex]::Escape($productVersion) })
    $staleSetups = @($allSetups | Where-Object { $_.Name -notmatch [regex]::Escape($productVersion) })

    if ($currentSetups.Count -eq 0) {
        Add-Result "NSIS 安装包 $productVersion" 'FAIL' `
            "没有 $productVersion 的安装包（目录里有 $($allSetups.Count) 个其他版本）"
    } else {
        foreach ($setup in $currentSetups) {
            $hash = (Get-FileHash -LiteralPath $setup.FullName -Algorithm SHA256).Hash
            Add-Result "安装包 $($setup.Name)" 'PASS' `
                "$([math]::Round($setup.Length / 1MB, 2)) MiB / SHA256 $hash"
        }
    }
    if ($staleSetups.Count -gt 0) {
        Add-Result '历史安装包残留' 'INFO' `
            "$($staleSetups.Count) 个旧版本仍在 bundle/nsis（$($staleSetups.Name -join ', ')），发布前确认不要发错"
    }
}

# ---------------------------------------------------------------- 汇总
Write-Host "`n=== 汇总 ===" -ForegroundColor White
$pass = @($results | Where-Object Status -eq 'PASS').Count
$fail = @($results | Where-Object Status -eq 'FAIL').Count
$skip = @($results | Where-Object Status -eq 'SKIP').Count

$results | Where-Object { $_.Status -ne 'PASS' } | Format-Table Name, Status, Detail -AutoSize -Wrap

Write-Host "PASS $pass / FAIL $fail / SKIP $skip" -ForegroundColor $(if ($fail -gt 0) { 'Red' } else { 'Green' })
if ($fail -gt 0) {
    Write-Host "`n自动化部分有失败项。人工清单见 docs/architecture/release-manual-tests.md" -ForegroundColor Red
    exit 1
}
Write-Host "`n自动化部分全绿。接下来跑人工清单：docs/architecture/release-manual-tests.md" -ForegroundColor Green
exit 0
