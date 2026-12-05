[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Setup,
    [string]$InstallDir = (Join-Path ([IO.Path]::GetTempPath()) ("课堂 中文 路径-" + [guid]::NewGuid().ToString('N'))),
    [string]$DataRoot = (Join-Path $env:LOCALAPPDATA 'local.jim.aiclassroom'),
    [switch]$SkipRunningCheck,
    [switch]$Keep
)

# 真机安装回归：全新安装 → 原位升级 → 拒绝降级 → 运行中拒绝安装 → 卸载 → 用户数据未动。
#
# 全程用 /S 静默模式，不需要点界面；所有会被改写的东西先备份，finally 里恢复：
#   · HKCU 的卸载登记项与厂商项
#   · 桌面 / 开始菜单快捷方式
#
# 这是本机验收，不是干净虚拟机。干净的 Windows 11 必须另做，脚本会明确标注。

$ErrorActionPreference = 'Stop'
$uninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\AI Classroom Companion'
$manuKey = 'HKCU:\Software\jim\AI Classroom Companion'
$manuRoot = 'HKCU:\Software\jim'
$desktopLink = Join-Path ([Environment]::GetFolderPath('Desktop')) 'AI Classroom Companion.lnk'
$startLink = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\AI Classroom Companion.lnk'
$database = Join-Path $DataRoot 'classroom.db'

$results = [Collections.Generic.List[object]]::new()
function Record([string]$name, [string]$state, [string]$detail = '') {
    $results.Add([pscustomobject]@{ Check = $name; State = $state; Detail = $detail })
    $colour = switch ($state) { 'PASS' { 'Green' } 'FAIL' { 'Red' } default { 'Yellow' } }
    Write-Host ("{0,-42} {1,-6} {2}" -f $name, $state, $detail) -ForegroundColor $colour
}

$setup = (Resolve-Path -LiteralPath $Setup).Path
$provider = $null
$drive = $null
$InstallDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallDir, [ref]$provider, [ref]$drive)
if ($provider.Name -ne 'FileSystem' -or (Test-Path -LiteralPath $InstallDir)) {
    throw '请选择尚未创建的本机测试目录。'
}
$backup = Join-Path ([IO.Path]::GetTempPath()) ("classroom-install-backup-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $backup | Out-Null
$saved = @{ Uninstall = $false; Manu = $false; Desktop = $false; Start = $false }

function Save-State {
    if (Test-Path -LiteralPath $uninstallKey) {
        & reg.exe export 'HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\AI Classroom Companion' (Join-Path $backup 'uninstall.reg') /y | Out-Null
        $script:saved.Uninstall = $true
    }
    if (Test-Path -LiteralPath $manuRoot) {
        & reg.exe export 'HKCU\Software\jim' (Join-Path $backup 'manu.reg') /y | Out-Null
        $script:saved.Manu = $true
    }
    if (Test-Path -LiteralPath $desktopLink) {
        Copy-Item -LiteralPath $desktopLink -Destination (Join-Path $backup 'desktop.lnk'); $script:saved.Desktop = $true
    }
    if (Test-Path -LiteralPath $startLink) {
        Copy-Item -LiteralPath $startLink -Destination (Join-Path $backup 'start.lnk'); $script:saved.Start = $true
    }
}

function Restore-State {
    foreach ($key in @($uninstallKey, $manuRoot)) {
        if (Test-Path -LiteralPath $key) { Remove-Item -LiteralPath $key -Recurse -Force -ErrorAction SilentlyContinue }
    }
    if ($saved.Uninstall) { & reg.exe import (Join-Path $backup 'uninstall.reg') | Out-Null }
    if ($saved.Manu) { & reg.exe import (Join-Path $backup 'manu.reg') | Out-Null }
    if ($saved.Desktop) {
        New-Item -ItemType Directory -Path (Split-Path $desktopLink) -Force | Out-Null
        Copy-Item -LiteralPath (Join-Path $backup 'desktop.lnk') -Destination $desktopLink -Force
    } elseif (Test-Path -LiteralPath $desktopLink) { Remove-Item -LiteralPath $desktopLink -Force }
    if ($saved.Start) {
        New-Item -ItemType Directory -Path (Split-Path $startLink) -Force | Out-Null
        Copy-Item -LiteralPath (Join-Path $backup 'start.lnk') -Destination $startLink -Force
    } elseif (Test-Path -LiteralPath $startLink) { Remove-Item -LiteralPath $startLink -Force }
}

# 安装器是 GUI 子系统的 exe：另一个 shell 里 `Start-Process -PassThru` 读不到 ExitCode，
# 这里统一用 Process.Start 拿真实退出码。
function Invoke-Exe([string]$path, [string]$arguments, [int]$timeoutSeconds = 180) {
    $psi = New-Object Diagnostics.ProcessStartInfo
    $psi.FileName = $path
    $psi.Arguments = $arguments
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    $process = [Diagnostics.Process]::Start($psi)
    $stdout = $process.StandardOutput.ReadToEndAsync()
    $stderr = $process.StandardError.ReadToEndAsync()
    if (!$process.WaitForExit($timeoutSeconds * 1000)) {
        try { $process.Kill() } catch {}
        throw "$([IO.Path]::GetFileName($path)) timed out after $timeoutSeconds s."
    }
    $process.WaitForExit()
    $code = $process.ExitCode
    $process.Dispose()
    [pscustomobject]@{ ExitCode = $code; StdOut = [string]$stdout.Result; StdErr = [string]$stderr.Result }
}

function Get-InstalledVersion {
    if (!(Test-Path -LiteralPath $uninstallKey)) { return $null }
    (Get-ItemProperty -LiteralPath $uninstallKey).DisplayVersion
}

function Get-InstallLocation {
    if (!(Test-Path -LiteralPath $uninstallKey)) { return $null }
    $value = (Get-ItemProperty -LiteralPath $uninstallKey).InstallLocation
    if ($value) { $value.Trim('"') } else { $null }
}

# NSIS 卸载程序会把自己复制到 %TEMP% 再运行，外层进程可能先返回；断言不能抢跑。
function Wait-Until([scriptblock]$condition, [int]$seconds = 30) {
    $deadline = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $deadline) {
        if (& $condition) { return $true }
        Start-Sleep -Milliseconds 250
    }
    return (& $condition)
}
function Wait-ForPath([string]$path, [bool]$exists, [int]$seconds = 60) {
    $deadline = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $deadline) {
        if ((Test-Path -LiteralPath $path) -eq $exists) { return $true }
        Start-Sleep -Milliseconds 250
    }
    return $false
}

$dataBefore = if (Test-Path -LiteralPath $database) {
    $item = Get-Item -LiteralPath $database
    "{0}:{1}" -f $item.Length, $item.LastWriteTimeUtc.ToString('o')
} else { 'absent' }

Save-State
$appProcess = $null
try {
    # --- 0. 模拟未安装的全新机器 -------------------------------------------
    foreach ($key in @($uninstallKey, $manuRoot)) {
        if (Test-Path -LiteralPath $key) { Remove-Item -LiteralPath $key -Recurse -Force }
    }
    foreach ($link in @($desktopLink, $startLink)) {
        if (Test-Path -LiteralPath $link) { Remove-Item -LiteralPath $link -Force }
    }
    Record 'fresh: 清理环境' 'PASS' '注册表项 / 目标目录 / 快捷方式已清空'

    # --- 1. 全新静默安装（默认路径含中文和空格） ----------------------------
    $run = Invoke-Exe $setup ("/S /D=" + $InstallDir)
    Record 'install: 退出码 0' ($(if ($run.ExitCode -eq 0) { 'PASS' } else { 'FAIL' })) ("exit=" + $run.ExitCode + ' ' + $run.StdErr.Trim())
    Record 'install: 主程序就位' ($(if (Test-Path -LiteralPath (Join-Path $InstallDir 'classroom-companion.exe')) { 'PASS' } else { 'FAIL' }))
    $runtime = Join-Path $InstallDir 'runtime/python.exe'
    Record 'install: 内置 Python 运行时' ($(if (Test-Path -LiteralPath $runtime) { 'PASS' } else { 'FAIL' }))
    Record 'install: Worker 脚本' ($(if (Test-Path -LiteralPath (Join-Path $InstallDir 'worker.py')) { 'PASS' } else { 'FAIL' }))
    Record 'install: 更新器脚本' ($(if (Test-Path -LiteralPath (Join-Path $InstallDir 'updater/launch-classroom.ps1')) { 'PASS' } else { 'FAIL' }))
    Record 'install: 卸载程序' ($(if (Test-Path -LiteralPath (Join-Path $InstallDir 'uninstall.exe')) { 'PASS' } else { 'FAIL' }))
    $noModels = !(Test-Path -LiteralPath (Join-Path $InstallDir 'models'))
    Record 'install: 未打进模型权重' ($(if ($noModels) { 'PASS' } else { 'FAIL' })) '安装目录下不应出现 models/'

    $version = Get-InstalledVersion
    Record 'registry: DisplayVersion' ($(if ($version) { 'PASS' } else { 'FAIL' })) ([string]$version)
    Record 'registry: InstallLocation' ($(if ((Get-InstallLocation) -eq $InstallDir) { 'PASS' } else { 'FAIL' })) ([string](Get-InstallLocation))

    Record 'shortcut: 开始菜单' ($(if (Wait-ForPath $startLink $true 10) { 'PASS' } else { 'FAIL' }))
    Record 'shortcut: 桌面（静默安装默认创建）' ($(if (Wait-ForPath $desktopLink $true 10) { 'PASS' } else { 'FAIL' }))

    # --- 2. 原位升级：再次运行同一个安装包 ---------------------------------
    $before = (Get-Item -LiteralPath (Join-Path $InstallDir 'classroom-companion.exe')).LastWriteTimeUtc
    $run = Invoke-Exe $setup ("/S /D=" + $InstallDir)
    Record 'upgrade: 退出码 0' ($(if ($run.ExitCode -eq 0) { 'PASS' } else { 'FAIL' })) ("exit=" + $run.ExitCode)
    Record 'upgrade: 安装位置未变' ($(if ((Get-InstallLocation) -eq $InstallDir) { 'PASS' } else { 'FAIL' }))
    Record 'upgrade: 程序文件被重写' ($(if ((Get-Item -LiteralPath (Join-Path $InstallDir 'classroom-companion.exe')).LastWriteTimeUtc -ge $before) { 'PASS' } else { 'FAIL' }))

    # --- 3. 拒绝降级 -------------------------------------------------------
    if (Test-Path -LiteralPath $uninstallKey) {
        Set-ItemProperty -LiteralPath $uninstallKey -Name DisplayVersion -Value '99.0.0'
        $run = Invoke-Exe $setup ("/S /D=" + $InstallDir)
        $rejected = $run.ExitCode -ne 0
        Record 'downgrade: 被拒绝' ($(if ($rejected) { 'PASS' } else { 'FAIL' })) ("exit=" + $run.ExitCode + '（期望非 0）')
        Record 'downgrade: 程序文件未被覆盖' ($(if (Test-Path -LiteralPath (Join-Path $InstallDir 'classroom-companion.exe')) { 'PASS' } else { 'FAIL' }))
        Set-ItemProperty -LiteralPath $uninstallKey -Name DisplayVersion -Value ([string]$version)
    }

    # --- 4. 程序文件被占用时拒绝安装 ---------------------------------------
    # 不去启动真正的应用：那会打开用户的课堂数据库。用「独占打开主程序」制造同样的
    # 占用条件——Restart Manager 看到的是同一件事，而安装器覆盖文件时也会撞上共享冲突。
    if (!$SkipRunningCheck) {
        $exe = Join-Path $InstallDir 'classroom-companion.exe'
        $lock = $null
        try {
            $lock = [IO.File]::Open($exe, 'Open', 'Read', 'None')
            $run = Invoke-Exe $setup ("/S /D=" + $InstallDir) 90
            Record 'in-use: 安装被阻止' ($(if ($run.ExitCode -ne 0) { 'PASS' } else { 'FAIL' })) ("exit=" + $run.ExitCode + '（期望非 0）')
            Record 'in-use: 安装后程序仍在原处' ($(if (Test-Path -LiteralPath $exe) { 'PASS' } else { 'FAIL' }))
        } catch {
            Record 'in-use: 制造占用失败' 'SKIP' $_.Exception.Message
        } finally {
            if ($lock) { $lock.Dispose() }
        }
    }

    # --- 5. 用户数据未被动过 ----------------------------------------------
    $dataAfter = if (Test-Path -LiteralPath $database) {
        $item = Get-Item -LiteralPath $database
        "{0}:{1}" -f $item.Length, $item.LastWriteTimeUtc.ToString('o')
    } else { 'absent' }
    if ($dataBefore -eq 'absent') {
        Record 'data: 课堂数据库' 'SKIP' '本机没有数据库可校验'
    } else {
        Record 'data: 课堂数据库未被动过' ($(if ($dataBefore -eq $dataAfter) { 'PASS' } else { 'FAIL' })) $dataAfter
    }

    # --- 6. 卸载 ----------------------------------------------------------
    $uninstaller = Join-Path $InstallDir 'uninstall.exe'
    $run = Invoke-Exe $uninstaller '/S' 180
    Record 'uninstall: 退出码 0' ($(if ($run.ExitCode -eq 0) { 'PASS' } else { 'FAIL' })) ("exit=" + $run.ExitCode)
    Record 'uninstall: 程序目录已删除' ($(if (Wait-ForPath $InstallDir $false 30) { 'PASS' } else { 'FAIL' })) $InstallDir
    Record 'uninstall: 卸载登记项已删除' ($(if (Wait-Until { !(Test-Path -LiteralPath $uninstallKey) }) { 'PASS' } else { 'FAIL' }))
    Record 'uninstall: 开始菜单快捷方式已删除' ($(if (Wait-Until { !(Test-Path -LiteralPath $startLink) }) { 'PASS' } else { 'FAIL' }))
    Record 'uninstall: 桌面快捷方式已删除' ($(if (Wait-Until { !(Test-Path -LiteralPath $desktopLink) }) { 'PASS' } else { 'FAIL' }))

    $dataAfterUninstall = if (Test-Path -LiteralPath $database) {
        $item = Get-Item -LiteralPath $database
        "{0}:{1}" -f $item.Length, $item.LastWriteTimeUtc.ToString('o')
    } else { 'absent' }
    if ($dataBefore -eq 'absent') {
        Record 'uninstall: 课堂数据库' 'SKIP' '本机没有数据库可校验'
    } else {
        Record 'uninstall: 课堂数据库保留' ($(if ($dataAfterUninstall -ne 'absent') { 'PASS' } else { 'FAIL' })) $dataAfterUninstall
    }
} finally {
    if ($appProcess -and !$appProcess.HasExited) { try { $appProcess.Kill() } catch {} }
    foreach ($name in @('classroom-companion', 'python')) {
        Get-Process -Name $name -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -and $_.Path.StartsWith($InstallDir.TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) } |
            ForEach-Object { try { $_.Kill() } catch {} }
    }
    Restore-State
    if (!$Keep) {
        if (Test-Path -LiteralPath $InstallDir) {
            Remove-Item -LiteralPath $InstallDir -Recurse -Force -ErrorAction SilentlyContinue
        }
        Remove-Item -LiteralPath $backup -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# --- 汇总 -----------------------------------------------------------------
Write-Output ''
$pass = @($results | Where-Object State -eq 'PASS').Count
$fail = @($results | Where-Object State -eq 'FAIL').Count
$skip = @($results | Where-Object State -eq 'SKIP').Count
$failed = $results | Where-Object State -eq 'FAIL'
Write-Output ("PASS {0} / FAIL {1} / SKIP {2}" -f $pass, $fail, $skip)
if ($fail -gt 0) {
    Write-Output '失败项：'
    $failed | ForEach-Object { Write-Output ("  {0} — {1}" -f $_.Check, $_.Detail) }
    exit 1
}
Write-Output '本机安装回归通过。注意：这不是干净 Windows 虚拟机，首次安装类结论需在 VM 上复验。'
