<#
.SYNOPSIS
    验证 AI Classroom Companion 完整安装包的「原位升级 + 数据保留 + 卸载回滚」流程，逐项输出 PASS/FAIL。

.DESCRIPTION
    步骤：
      1 前置检查（两个安装包、DataRoot、运行中进程、既有安装登记、计数工具）
      2 记录升级前状态（Uninstall 注册表项、DataRoot 文件清单与 SHA-256、数据库计数）
      3 静默安装旧版 → 启动一次并等待窗口 → 正常关闭 → 复核 lessons
      4 静默安装新版（NSIS /UPDATE /P）→ 同样启动验证
      5 对比：InstallLocation 未变、DataRoot 文件未减少、数据库计数一致、DisplayVersion 已更新
      6 静默卸载新版 → 确认 DataRoot 仍在且计数不变
      7 汇总（PASS/FAIL 计数，退出码 = 失败项数）

    与现有发布脚本的约定保持一致：
      - 数据库位置为 <课堂库>\database\classroom.db（apps/desktop/src-tauri/src/library.rs）。
      - 启动实例时把 CLASSROOM_DATA 指向课堂库，结束后还原（launch-classroom.ps1 的 Launch 分支做法）。
      - 安装登记取自 Tauri NSIS 模板的 UNINSTKEY（Software\Microsoft\Windows\CurrentVersion\Uninstall\<产品名>），
        当前为 currentUser 安装，登记在 HKCU；HKLM 与 WOW6432Node 一并检查。
      - InstallLocation 由 Tauri 写入时会带引号，比较前先归一化（unified-installer.nsh 已注明该事实）。

    只读性：注册表用 OpenSubKey(readOnly)，SQLite 用 mode=ro 打开；失败时退化为读取临时副本，不动原库。
    安全性：脚本只关停由它自己启动、且可执行文件路径等于本次安装路径的进程。

.PARAMETER FromInstaller
    旧版完整安装包（.exe）。

.PARAMETER ToInstaller
    新版完整安装包（.exe），升级时以 /UPDATE /P 覆盖安装。

.PARAMETER DataRoot
    已铺好合成数据的课堂库根目录，需含 database\classroom.db。

.PARAMETER WorkDir
    临时工作目录，默认 %TEMP%\classroom-upgrade-<guid>。

.PARAMETER DryRun
    只打印计划（每步命令、要读的注册表键），不安装、不卸载、不启动、不写任何文件。

.PARAMETER AllowExistingInstall
    允许机器上已存在同名安装登记。默认拒绝，避免把用户真实安装当作测试样本覆盖或卸载。

.PARAMETER WindowTimeoutSeconds
    等待应用主窗口出现的超时秒数，默认 120。

.PARAMETER PythonPath
    指定用于只读读取数据库计数的 python.exe；默认优先用仓库内打包运行时。

.PARAMETER ProductName
    产品名，默认 AI Classroom Companion（NSIS PRODUCTNAME，同时决定 Uninstall 键名与 DisplayName）。

.PARAMETER AppId
    应用标识，默认 local.jim.aiclassroom，用于定位 %APPDATA%\<标识>\location.json。
#>
[CmdletBinding()]
param(
    [string]$FromInstaller,
    [string]$ToInstaller,
    [string]$DataRoot,
    [string]$WorkDir,
    [switch]$DryRun,
    [switch]$AllowExistingInstall,
    [int]$WindowTimeoutSeconds = 120,
    [string]$PythonPath,
    [string]$ProductName = 'AI Classroom Companion',
    [string]$AppId = 'local.jim.aiclassroom'
)

$ErrorActionPreference = 'Stop'

$usage = @'
用法:
  scripts/release/verify-upgrade.ps1 -FromInstaller <旧版安装包> -ToInstaller <新版安装包> -DataRoot <课堂库目录>
                                     [-WorkDir <临时目录>] [-DryRun] [-AllowExistingInstall]
                                     [-WindowTimeoutSeconds <秒>] [-PythonPath <python.exe>]
                                     [-ProductName <名称>] [-AppId <标识>]

  -DataRoot   已铺好合成数据的课堂库根目录（需含 database\classroom.db）
  -WorkDir    临时工作目录，默认 %TEMP%\classroom-upgrade-<guid>
  -DryRun     只打印计划（每步命令与要读的注册表键），不安装、不卸载、不启动
  退出码      0 = 全部 PASS；N = 失败项数；2 = 缺少必要参数
'@

$missing = @()
if (!$FromInstaller) { $missing += '-FromInstaller' }
if (!$ToInstaller) { $missing += '-ToInstaller' }
if (!$DataRoot) { $missing += '-DataRoot' }
if ($missing.Count -gt 0) {
    Write-Host ('缺少必要参数: ' + ($missing -join ', ')) -ForegroundColor Red
    Write-Host $usage
    exit 2
}

if (!$WorkDir) {
    $WorkDir = Join-Path $env:TEMP ('classroom-upgrade-' + [guid]::NewGuid().ToString('N'))
}

$script:WorkDir = $WorkDir
$script:WindowTimeoutSeconds = if ($WindowTimeoutSeconds -gt 0) { $WindowTimeoutSeconds } else { 120 }
$script:Checks = [Collections.Generic.List[object]]::new()
$script:Log = [Collections.Generic.List[string]]::new()
$script:PythonHost = $null
$script:DbCountScript = @'
import json
import pathlib
import sqlite3
import sys

path = pathlib.Path(sys.argv[1])
mode = sys.argv[2] if len(sys.argv) > 2 else "ro"
uri = path.as_uri() + "?mode=" + mode
connection = sqlite3.connect(uri, uri=True)
counts = {}
try:
    for table in ("lessons", "removed_lessons", "jobs"):
        try:
            counts[table] = connection.execute("SELECT COUNT(*) FROM " + table).fetchone()[0]
        except sqlite3.Error:
            counts[table] = None
finally:
    connection.close()
sys.stdout.write(json.dumps(counts))
'@

# ---------------------------------------------------------------------------
# 输出与记账
# ---------------------------------------------------------------------------

function Write-Log {
    param([string]$Text, [string]$Color = 'Gray')
    Write-Host $Text -ForegroundColor $Color
    $script:Log.Add($Text)
}

function Write-Step {
    param([string]$Number, [string]$Title)
    Write-Log ''
    Write-Log ("[步骤 {0}] {1}" -f $Number, $Title) 'Cyan'
}

function Add-Check {
    param([string]$Name, [bool]$Ok, [string]$Detail)
    $script:Checks.Add([pscustomobject]@{ Name = $Name; Ok = $Ok; Detail = $Detail })
    if ($Ok) {
        Write-Log ("PASS {0} — {1}" -f $Name, $Detail) 'Green'
    } else {
        Write-Log ("FAIL {0} — {1}" -f $Name, $Detail) 'Red'
    }
}

function Save-VerificationLog {
    try {
        if (!(Test-Path -LiteralPath $script:WorkDir)) { return }
        $path = Join-Path $script:WorkDir 'verify-upgrade.log'
        Set-Content -LiteralPath $path -Value $script:Log -Encoding utf8
        Write-Host ("日志: " + $path) -ForegroundColor DarkGray
    } catch {
        Write-Host ('日志写入失败: ' + $_.Exception.Message) -ForegroundColor Yellow
    }
}

function Complete-Run {
    $failures = @($script:Checks | Where-Object { !$_.Ok }).Count
    $passes = $script:Checks.Count - $failures
    Write-Log ''
    $color = if ($failures -eq 0) { 'Green' } else { 'Red' }
    Write-Log ("汇总: {0} 项 PASS / {1} 项 FAIL" -f $passes, $failures) $color
    if ($failures -gt 0) {
        foreach ($check in @($script:Checks | Where-Object { !$_.Ok })) {
            Write-Log ("  失败项: {0} — {1}" -f $check.Name, $check.Detail) 'Red'
        }
    }
    Save-VerificationLog
    if ($failures -gt 255) { $failures = 255 }
    exit $failures
}

# ---------------------------------------------------------------------------
# 注册表 / 路径
# ---------------------------------------------------------------------------

function Get-UninstallKeyPaths {
    param([string]$Name)
    @(
        'HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\' + $Name
        'HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall\' + $Name
        'HKLM\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\' + $Name
    )
}

function ConvertTo-NormalizedInstallPath {
    param([string]$Value)
    if (!$Value) { return $null }
    $trimmed = $Value.Trim().Trim('"').Trim()
    if (!$trimmed) { return $null }
    try { $full = [IO.Path]::GetFullPath($trimmed) } catch { $full = $trimmed }
    return $full.TrimEnd('\', '/')
}

function Read-InstallRecord {
    param([string]$Name)
    $records = @()
    foreach ($full in @(Get-UninstallKeyPaths $Name)) {
        $separator = $full.IndexOf('\')
        $hive = $full.Substring(0, $separator)
        $subKey = $full.Substring($separator + 1)
        $baseKey = if ($hive -eq 'HKCU') {
            [Microsoft.Win32.Registry]::CurrentUser
        } else {
            [Microsoft.Win32.Registry]::LocalMachine
        }
        $key = $null
        try { $key = $baseKey.OpenSubKey($subKey, $false) } catch { $key = $null }
        if (!$key) { continue }
        try {
            $records += [pscustomobject]@{
                Root            = $full
                DisplayName     = [string]$key.GetValue('DisplayName')
                DisplayVersion  = [string]$key.GetValue('DisplayVersion')
                InstallLocation = ConvertTo-NormalizedInstallPath ([string]$key.GetValue('InstallLocation'))
                UninstallString = [string]$key.GetValue('UninstallString')
            }
        } finally {
            $key.Dispose()
        }
    }
    return $records
}

function Format-InstallRecord {
    param($Record)
    if (!$Record) { return '无安装登记' }
    return ('{0} | DisplayName={1} | DisplayVersion={2} | InstallLocation={3}' -f `
        $Record.Root, $Record.DisplayName, $Record.DisplayVersion, $Record.InstallLocation)
}

function Get-UninstallerPath {
    param($Record)
    if (!$Record) { return $null }
    if ($Record.InstallLocation) {
        $candidate = Join-Path $Record.InstallLocation 'uninstall.exe'
        if (Test-Path -LiteralPath $candidate) { return $candidate }
    }
    $text = [string]$Record.UninstallString
    $text = $text.Trim()
    if (!$text) { return $null }
    if ($text.StartsWith('"')) {
        $end = $text.IndexOf('"', 1)
        if ($end -gt 1) { return $text.Substring(1, $end - 1) }
    }
    return ($text -split '\s+')[0]
}

# ---------------------------------------------------------------------------
# 安装包 / 文件清单 / 数据库
# ---------------------------------------------------------------------------

function Get-DeclaredVersion {
    param([string]$Path)
    $info = (Get-Item -LiteralPath $Path).VersionInfo
    foreach ($value in @($info.ProductVersion, $info.FileVersion)) {
        if ($value -and $value.Trim()) { return $value.Trim() }
    }
    return $null
}

function Get-InstallerIdentity {
    param([string]$Path)
    $item = Get-Item -LiteralPath $Path -ErrorAction Stop
    if ($item.PSIsContainer) { throw ('不是文件: ' + $Path) }
    $hash = (Get-FileHash -LiteralPath $item.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    return [pscustomobject]@{
        Path    = $item.FullName
        Length  = $item.Length
        Sha     = $hash
        Version = Get-DeclaredVersion $item.FullName
    }
}

function Get-DataRootInventory {
    param([string]$Root)
    $item = Get-Item -LiteralPath $Root -ErrorAction Stop
    if (!$item.PSIsContainer) { throw ('DataRoot 不是目录: ' + $Root) }
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw ('DataRoot 是符号链接/联接点，拒绝: ' + $Root)
    }
    $prefix = $item.FullName.TrimEnd('\', '/')
    $files = [Collections.Generic.Dictionary[string, object]]::new([StringComparer]::OrdinalIgnoreCase)
    $links = 0
    foreach ($entry in Get-ChildItem -LiteralPath $prefix -Recurse -File -Force -ErrorAction Stop) {
        if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) { $links++; continue }
        $relative = $entry.FullName.Substring($prefix.Length).TrimStart('\', '/')
        $files[$relative] = [pscustomobject]@{
            Sha    = (Get-FileHash -LiteralPath $entry.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
            Length = $entry.Length
        }
    }
    return [pscustomobject]@{ Root = $prefix; Files = $files; ReparseLinks = $links }
}

function Compare-DataRootInventory {
    param($Before, $After)
    $missing = @()
    $changed = @()
    $added = @()
    foreach ($relative in @($Before.Files.Keys)) {
        if (!$After.Files.ContainsKey($relative)) { $missing += $relative; continue }
        if ($Before.Files[$relative].Sha -ne $After.Files[$relative].Sha) { $changed += $relative }
    }
    foreach ($relative in @($After.Files.Keys)) {
        if (!$Before.Files.ContainsKey($relative)) { $added += $relative }
    }
    return [pscustomobject]@{ Missing = $missing; Changed = $changed; Added = $added }
}

function Resolve-PythonHost {
    if ($PythonPath) {
        if (Test-Path -LiteralPath $PythonPath) { return (Get-Item -LiteralPath $PythonPath).FullName }
        return $null
    }
    $candidates = @()
    try {
        $repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
        $candidates += (Join-Path $repo 'apps/desktop/src-tauri/runtime/python.exe')
    } catch {
        # 仓库路径不可解析时继续尝试 PATH
    }
    $command = Get-Command python -ErrorAction SilentlyContinue
    if ($command) { $candidates += $command.Source }
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate)) {
            return (Get-Item -LiteralPath $candidate).FullName
        }
    }
    return $null
}

function Invoke-DatabaseCounter {
    param([string]$DatabasePath, [string]$Mode = 'ro')
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $output = & $script:PythonHost -c $script:DbCountScript $DatabasePath $Mode 2>&1
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    if ($code -ne 0) {
        throw ('python 读取数据库失败（exit {0}）：{1}' -f $code, (($output | Out-String).Trim()))
    }
    return ((($output | Out-String).Trim()) | ConvertFrom-Json)
}

function Read-DatabaseCounts {
    param([string]$DatabasePath)
    if (!(Test-Path -LiteralPath $DatabasePath)) { throw ('数据库不存在: ' + $DatabasePath) }
    try {
        $counts = Invoke-DatabaseCounter $DatabasePath 'ro'
    } catch {
        $snapshot = Join-Path $script:WorkDir ('db-snapshot-' + [guid]::NewGuid().ToString('N') + '.db')
        Copy-Item -LiteralPath $DatabasePath -Destination $snapshot -Force
        foreach ($suffix in @('-wal', '-shm')) {
            if (Test-Path -LiteralPath ($DatabasePath + $suffix)) {
                Copy-Item -LiteralPath ($DatabasePath + $suffix) -Destination ($snapshot + $suffix) -Force
            }
        }
        Write-Log ('  只读打开失败，改用临时副本计数: ' + $_.Exception.Message) 'Yellow'
        $counts = Invoke-DatabaseCounter $snapshot 'rw'
    }
    # 三张表全不可读说明这不是课堂库（或已损坏），不能当作"计数一致"放行。
    if ($null -eq $counts.lessons -and $null -eq $counts.removed_lessons -and $null -eq $counts.jobs) {
        throw ('数据库计数全部不可读（不是课堂库或已损坏）: ' + $DatabasePath)
    }
    return $counts
}

function Format-DatabaseCounts {
    param($Counts)
    if (!$Counts) { return '不可用' }
    $parts = @()
    foreach ($table in @('lessons', 'removed_lessons', 'jobs')) {
        $value = $Counts.$table
        $text = if ($null -eq $value) { '缺失' } else { [string]$value }
        $parts += ('{0}={1}' -f $table, $text)
    }
    return ($parts -join ' · ')
}

function Compare-DatabaseCounts {
    param($Before, $After, [string[]]$Tables = @('lessons', 'removed_lessons', 'jobs'))
    $differences = @()
    foreach ($table in $Tables) {
        $left = if ($Before) { $Before.$table } else { $null }
        $right = if ($After) { $After.$table } else { $null }
        $leftText = if ($null -eq $left) { '缺失' } else { [string]$left }
        $rightText = if ($null -eq $right) { '缺失' } else { [string]$right }
        if ($leftText -ne $rightText) {
            $differences += ('{0}: {1} → {2}' -f $table, $leftText, $rightText)
        }
    }
    return $differences
}

# ---------------------------------------------------------------------------
# 进程 / 安装 / 启动
# ---------------------------------------------------------------------------

function Get-ClassroomProcesses {
    @(Get-Process -Name classroom-companion -ErrorAction SilentlyContinue)
}

function Close-InstalledInstance {
    param([string]$Executable)
    $forced = $false
    foreach ($process in @(Get-ClassroomProcesses)) {
        try { $path = $process.Path } catch { $path = $null }
        if (!$path -or $path -ine $Executable) { continue }
        if ($process.HasExited) { continue }
        [void]$process.CloseMainWindow()
        if (!$process.WaitForExit(30000)) {
            try { $process.Kill() } catch { }
            [void]$process.WaitForExit(10000)
            $forced = $true
        }
    }
    return $forced
}

function Invoke-Package {
    param([string]$File, [string[]]$Arguments, [string]$Label)
    $display = '"{0}" {1}' -f $File, ($Arguments -join ' ')
    Write-Log ('  > ' + $display) 'DarkGray'
    $process = Start-Process -FilePath $File -ArgumentList $Arguments -Wait -PassThru
    Write-Log ("    {0} exit code = {1}" -f $Label, $process.ExitCode)
    return $process.ExitCode
}

function Start-ClassroomWindow {
    param([string]$Executable, [string]$Library)
    $previous = $env:CLASSROOM_DATA
    try {
        $env:CLASSROOM_DATA = $Library
        Write-Log ('  > $env:CLASSROOM_DATA = "{0}"; Start-Process "{1}"' -f $Library, $Executable) 'DarkGray'
        $process = Start-Process -FilePath $Executable -PassThru
        $deadline = [DateTime]::UtcNow.AddSeconds($script:WindowTimeoutSeconds)
        while ([DateTime]::UtcNow -lt $deadline) {
            Start-Sleep -Milliseconds 250
            $process.Refresh()
            if ($process.HasExited) { break }
            if ($process.MainWindowHandle -ne [IntPtr]::Zero) { break }
        }
        $process.Refresh()
        if ($process.HasExited) {
            return [pscustomobject]@{ Window = $false; TimedOut = $false; Forced = $false; ExitCode = $process.ExitCode }
        }
        if ($process.MainWindowHandle -eq [IntPtr]::Zero) {
            try { $process.Kill() } catch { }
            [void]$process.WaitForExit(15000)
            return [pscustomobject]@{ Window = $false; TimedOut = $true; Forced = $true; ExitCode = $null }
        }
        [void]$process.CloseMainWindow()
        $forced = $false
        if (!$process.WaitForExit(60000)) {
            try { $process.Kill() } catch { }
            [void]$process.WaitForExit(10000)
            $forced = $true
        }
        $exitCode = if ($forced) { $null } else { $process.ExitCode }
        return [pscustomobject]@{ Window = $true; TimedOut = $false; Forced = $forced; ExitCode = $exitCode }
    } finally {
        $env:CLASSROOM_DATA = $previous
    }
}

function Format-LaunchResult {
    param($Result)
    if (!$Result) { return '未启动' }
    $parts = @()
    $parts += ('窗口=' + $(if ($Result.Window) { '已显示' } else { '未显示' }))
    if ($Result.TimedOut) { $parts += '等待窗口超时' }
    if ($Result.Forced) { $parts += '强制结束' }
    if ($null -ne $Result.ExitCode) { $parts += ('exit code=' + $Result.ExitCode) }
    return ($parts -join ' · ')
}

# ---------------------------------------------------------------------------
# DryRun：只打印计划
# ---------------------------------------------------------------------------

function Show-Plan {
    $keys = @(Get-UninstallKeyPaths $ProductName)
    $defaultWorkDir = $script:WorkDir
    $locationFile = Join-Path (Join-Path $env:APPDATA $AppId) 'location.json'
    $plan = @()
    $plan += ''
    $plan += '== AI Classroom Companion 原位升级验证 — 计划（-DryRun，不安装 / 不卸载 / 不启动） =='
    $plan += ''
    $plan += ('参数:')
    $plan += ('  -FromInstaller          {0}' -f $FromInstaller)
    $plan += ('  -ToInstaller            {0}' -f $ToInstaller)
    $plan += ('  -DataRoot               {0}' -f $DataRoot)
    $plan += ('  -WorkDir                {0}' -f $defaultWorkDir)
    $plan += ('  -ProductName            {0}' -f $ProductName)
    $plan += ('  -AppId                  {0}' -f $AppId)
    $plan += ('  -AllowExistingInstall   {0}' -f $AllowExistingInstall.IsPresent)
    $plan += ('  等待窗口超时            {0} 秒' -f $script:WindowTimeoutSeconds)
    $plan += ('  数据库计数工具          {0}' -f $(if ($PythonPath) { $PythonPath } else { '<仓库 apps/desktop/src-tauri/runtime/python.exe>，缺失时回退到 PATH 上的 python' }))
    $plan += ''
    $plan += '[步骤 1] 前置检查'
    $plan += ('  Get-Item -LiteralPath "{0}"                  # 必须存在且为文件' -f $FromInstaller)
    $plan += ('  Get-FileHash -LiteralPath "{0}" -Algorithm SHA256' -f $FromInstaller)
    $plan += ('  (Get-Item -LiteralPath "{0}").Length        # 记录文件大小' -f $FromInstaller)
    $plan += ('  新版同理: "{0}"' -f $ToInstaller)
    $plan += '  两个安装包 SHA-256 必须不同（否则无法证明版本变化）'
    $plan += ('  Test-Path -LiteralPath "{0}"  # DataRoot 必须是普通目录（非符号链接）' -f $DataRoot)
    $plan += ('  Test-Path -LiteralPath "{0}"  # 数据库必须已由夹具准备好' -f (Join-Path $DataRoot 'database\classroom.db'))
    $plan += '  Get-Process -Name classroom-companion  # 必须为空，否则拒绝运行'
    $plan += ('  读注册表检查是否已有安装登记（{0} 处），有则拒绝，除非给 -AllowExistingInstall' -f $keys.Count)
    $plan += '  解析 python 主机（只读读取 SQLite 计数）'
    $plan += ''
    $plan += '[步骤 2] 记录升级前状态（全部只读）'
    $plan += '  读取以下 Uninstall 键的 DisplayName / DisplayVersion / InstallLocation / UninstallString：'
    foreach ($key in $keys) { $plan += ('    {0}' -f $key) }
    $plan += ('  Get-ChildItem -LiteralPath "{0}" -Recurse -File -Force  → 每个文件 Get-FileHash' -f $DataRoot)
    $plan += ('  SQLite 只读计数: file:///<DataRoot>/database/classroom.db?mode=ro → SELECT COUNT(*) FROM lessons / removed_lessons / jobs')
    $plan += ('  记录应用数据路径: "{0}"（存在则记 SHA-256）' -f $locationFile)
    $plan += ''
    $plan += '[步骤 3] 静默安装旧版并启动验证'
    $plan += ('  Start-Process -FilePath "{0}" -ArgumentList ''/S'' -Wait' -f $FromInstaller)
    $plan += '  重新读注册表，解析 InstallLocation，确认 <InstallLocation>\classroom-companion.exe 存在（记为旧版基线）'
    $plan += '  $env:CLASSROOM_DATA = <DataRoot>; Start-Process <旧版 exe>  → 等 MainWindowHandle != 0'
    $plan += '  CloseMainWindow()，必要时 Kill 兜底；退出码必须为 0（强制结束时只记录）'
    $plan += '  关闭后再次只读计数，确认 lessons 与基线一致'
    $plan += ''
    $plan += '[步骤 4] 原位升级（NSIS /UPDATE /P）并启动验证'
    $plan += ('  Start-Process -FilePath "{0}" -ArgumentList ''/S'',''/UPDATE'',''/P'' -Wait' -f $ToInstaller)
    $plan += '  /UPDATE 复用注册表记录的安装位置；/P 为被动模式；/S 抑制界面'
    $plan += '  重新读注册表，确认程序文件仍在；再次 CLASSROOM_DATA 启动、等窗口、关闭'
    $plan += '  关闭后再次只读计数，确认 lessons 与基线一致'
    $plan += ''
    $plan += '[步骤 5] 对比升级前后'
    $plan += '  InstallLocation（归一化后）与注册表根（HKCU/HKLM）都必须一致'
    $plan += '  DataRoot 文件相对路径集合不得减少；SHA-256 变化按 database/ 与日志归类为预期写入，其他文件列为待人工复核'
    $plan += '  数据库计数 lessons / removed_lessons / jobs 必须一致'
    $plan += '  DisplayVersion 必须变化，并等于 ToInstaller 的 VersionInfo（ProductVersion）'
    $plan += ''
    $plan += '[步骤 6] 静默卸载并确认数据保留'
    $plan += '  从 UninstallString 或 <InstallLocation>\uninstall.exe 取卸载程序，Start-Process ''/S'' -Wait'
    $plan += '  卸载后：Uninstall 键应消失；DataRoot 目录仍在；数据库计数仍与基线一致'
    $plan += ''
    $plan += '[步骤 7] 汇总'
    $plan += '  打印 N 项 PASS / M 项 FAIL，退出码 = M'
    $plan += ''
    Write-Host ($plan -join [Environment]::NewLine) -ForegroundColor Gray
    Write-Host ''
    Write-Host 'DryRun 完成：未执行安装、卸载、启动，也未写入任何文件。' -ForegroundColor Cyan
}

if ($DryRun) {
    Show-Plan
    exit 0
}

# ---------------------------------------------------------------------------
# 正式执行
# ---------------------------------------------------------------------------

$databasePath = Join-Path $DataRoot 'database\classroom.db'

try {
    if (!(Test-Path -LiteralPath $script:WorkDir)) {
        New-Item -ItemType Directory -Path $script:WorkDir -Force | Out-Null
    }

    Write-Log ''
    Write-Log ('AI Classroom Companion 原位升级验证 — {0:o}' -f [DateTimeOffset]::Now) 'Cyan'
    Write-Log ('工作目录: ' + $script:WorkDir) 'DarkGray'

    # -- 步骤 1 --------------------------------------------------------------
    Write-Step 1 '前置检查'

    $from = $null
    try {
        $from = Get-InstallerIdentity $FromInstaller
        Add-Check '1.1 旧版安装包可读' $true ('{0} · {1:N0} 字节 · SHA256 {2}' -f $from.Path, $from.Length, $from.Sha)
    } catch {
        Add-Check '1.1 旧版安装包可读' $false $_.Exception.Message
    }

    $to = $null
    try {
        $to = Get-InstallerIdentity $ToInstaller
        Add-Check '1.2 新版安装包可读' $true ('{0} · {1:N0} 字节 · SHA256 {2}' -f $to.Path, $to.Length, $to.Sha)
    } catch {
        Add-Check '1.2 新版安装包可读' $false $_.Exception.Message
    }

    if (!$from -or !$to) {
        Write-Log '两个安装包必须都可读，后续步骤无法进行。' 'Yellow'
        Complete-Run
    }

    Add-Check '1.3 两个安装包不同' ($from.Sha -ne $to.Sha) ('旧版 {0} / 新版 {1}' -f $from.Sha.Substring(0, 12), $to.Sha.Substring(0, 12))

    $dataRootOk = $false
    try {
        $rootItem = Get-Item -LiteralPath $DataRoot -ErrorAction Stop
        $dataRootOk = $rootItem.PSIsContainer -and
            !($rootItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -and
            (Test-Path -LiteralPath $databasePath)
        Add-Check '1.4 DataRoot 可用' $dataRootOk ('{0} · 数据库 {1}' -f $rootItem.FullName, $databasePath)
    } catch {
        Add-Check '1.4 DataRoot 可用' $false $_.Exception.Message
    }
    if (!$dataRootOk) {
        Write-Log 'DataRoot 必须是含 database\classroom.db 的普通目录（请先铺好合成夹具）。' 'Yellow'
        Complete-Run
    }
    $libraryRoot = $rootItem.FullName

    $running = @(Get-ClassroomProcesses)
    Add-Check '1.5 无运行中的课堂伴侣进程' ($running.Count -eq 0) $(if ($running.Count -eq 0) { '未发现 classroom-companion' } else { ('发现 {0} 个进程，PID: {1}' -f $running.Count, (($running | ForEach-Object { $_.Id }) -join ',')) })
    if ($running.Count -gt 0) {
        Write-Log '请先关闭正在运行的 app（脚本不会结束非本次启动的进程）。' 'Yellow'
        Complete-Run
    }

    $existing = @(Read-InstallRecord $ProductName)
    if ($existing.Count -gt 0 -and !$AllowExistingInstall) {
        Add-Check '1.6 起始无既有安装登记' $false ('已存在安装登记：{0}。默认拒绝覆盖/卸载真实安装；确认是隔离环境后加 -AllowExistingInstall。' -f (Format-InstallRecord $existing[0]))
        Complete-Run
    }
    Add-Check '1.6 起始无既有安装登记' $true $(if ($existing.Count -eq 0) { '未发现 Uninstall 登记' } else { ('已按 -AllowExistingInstall 允许：{0}' -f (Format-InstallRecord $existing[0])) })

    $script:PythonHost = Resolve-PythonHost
    Add-Check '1.7 数据库计数工具可用' ([bool]$script:PythonHost) $(if ($script:PythonHost) { $script:PythonHost } else { '未找到 python.exe：请加 -PythonPath 或用仓库内 apps/desktop/src-tauri/runtime/python.exe' })
    if (!$script:PythonHost) { Complete-Run }

    # -- 步骤 2 --------------------------------------------------------------
    Write-Step 2 '记录升级前状态（只读）'

    $preRegistry = @(Read-InstallRecord $ProductName)
    Add-Check '2.1 升级前注册表快照' $true ('已检查 {0} 处 Uninstall 键，命中 {1} 条：{2}' -f @(Get-UninstallKeyPaths $ProductName).Count, $preRegistry.Count, $(if ($preRegistry.Count) { Format-InstallRecord $preRegistry[0] } else { '无（干净环境）' }))

    $baselineFiles = $null
    try {
        $baselineFiles = Get-DataRootInventory $DataRoot
        Add-Check '2.2 DataRoot 文件清单与 SHA-256' $true ('{0} 个文件 · {1} 个链接已跳过 · database\classroom.db SHA256 {2}' -f `
            $baselineFiles.Files.Count, $baselineFiles.ReparseLinks, `
            $(if ($baselineFiles.Files.ContainsKey('database\classroom.db')) { $baselineFiles.Files['database\classroom.db'].Sha.Substring(0, 12) } else { '缺失' }))
    } catch {
        Add-Check '2.2 DataRoot 文件清单与 SHA-256' $false $_.Exception.Message
    }
    if (!$baselineFiles) {
        Write-Log '读不到 DataRoot 基准清单，5.2 无从对比，终止。' 'Yellow'
        Complete-Run
    }

    $baselineCounts = $null
    try {
        $baselineCounts = Read-DatabaseCounts $databasePath
        Add-Check '2.3 数据库计数（只读）' $true (Format-DatabaseCounts $baselineCounts)
        if ($null -eq $baselineCounts.lessons -or $baselineCounts.lessons -eq 0) {
            Write-Log '  提示: 夹具的 lessons 计数为 0 或缺失，后续只能证明 schema 可读，证明不了内容保留；建议预置至少 1 条 lessons。' 'Yellow'
        }
    } catch {
        Add-Check '2.3 数据库计数（只读）' $false $_.Exception.Message
        Complete-Run
    }

    $configDir = Join-Path $env:APPDATA $AppId
    $locationFile = Join-Path $configDir 'location.json'
    $locationSha = if (Test-Path -LiteralPath $locationFile) {
        (Get-FileHash -LiteralPath $locationFile -Algorithm SHA256).Hash.ToLowerInvariant()
    } else {
        $null
    }
    Add-Check '2.4 应用数据路径记录' $true $(if ($locationSha) { '{0} · SHA256 {1}' -f $locationFile, $locationSha.Substring(0, 12) } else { '{0} 未创建（首次安装/首次切换课堂库时才生成）' -f $locationFile })
    Write-Log ('  应用数据目录: {0}' -f $configDir) 'DarkGray'
    if ($env:CLASSROOM_DATA) {
        Write-Log ('  注意: 当前环境已设置 CLASSROOM_DATA={0}；脚本启动时会临时改为 -DataRoot 并在结束后还原。' -f $env:CLASSROOM_DATA) 'Yellow'
    }

    # -- 步骤 3 --------------------------------------------------------------
    Write-Step 3 '静默安装旧版并启动验证'

    $codeOld = $null
    try { $codeOld = Invoke-Package $from.Path @('/S') '旧版静默安装' } catch { Write-Log ('  安装失败: ' + $_.Exception.Message) 'Red' }
    Add-Check '3.1 旧版静默安装' ($codeOld -eq 0) $(if ($null -eq $codeOld) { '启动安装程序失败' } else { 'exit code = ' + $codeOld })

    $recordOld = @(Read-InstallRecord $ProductName) | Select-Object -First 1
    $exeOld = if ($recordOld -and $recordOld.InstallLocation) { Join-Path $recordOld.InstallLocation 'classroom-companion.exe' } else { $null }
    $oldInstalled = [bool]($exeOld -and (Test-Path -LiteralPath $exeOld))
    Add-Check '3.2 旧版安装登记与程序文件' $oldInstalled $(Format-InstallRecord $recordOld)

    if ($oldInstalled) {
        $forcedPre = Close-InstalledInstance $exeOld
        if ($forcedPre) { Write-Log '  安装程序自动启动了应用，已强制关闭。' 'Yellow' }
        $launchOld = $null
        try { $launchOld = Start-ClassroomWindow $exeOld $libraryRoot } catch { Write-Log ('  启动失败: ' + $_.Exception.Message) 'Red' }
        $oldLaunchOk = [bool]($launchOld -and $launchOld.Window -and ($launchOld.Forced -or $launchOld.ExitCode -eq 0))
        Add-Check '3.3 旧版启动并显示窗口' $oldLaunchOk (Format-LaunchResult $launchOld)

        try {
            $countsAfterOld = Read-DatabaseCounts $databasePath
            $diffOld = @(Compare-DatabaseCounts $baselineCounts $countsAfterOld @('lessons'))
            Add-Check '3.4 旧版读到 lessons' ($diffOld.Count -eq 0) ('基线 {0} → 启动后 {1}' -f (Format-DatabaseCounts $baselineCounts), (Format-DatabaseCounts $countsAfterOld))
        } catch {
            Add-Check '3.4 旧版读到 lessons' $false $_.Exception.Message
        }
    } else {
        Add-Check '3.3 旧版启动并显示窗口' $false '旧版未正确安装，跳过启动'
        Add-Check '3.4 旧版读到 lessons' $false '旧版未正确安装，跳过启动'
    }

    # -- 步骤 4 --------------------------------------------------------------
    Write-Step 4 '原位升级（/UPDATE /P）并启动验证'

    $codeNew = $null
    try { $codeNew = Invoke-Package $to.Path @('/S', '/UPDATE', '/P') '新版原位升级' } catch { Write-Log ('  升级失败: ' + $_.Exception.Message) 'Red' }
    Add-Check '4.1 原位升级安装' ($codeNew -eq 0) $(if ($null -eq $codeNew) { '启动升级程序失败' } else { 'exit code = ' + $codeNew })

    $recordNew = @(Read-InstallRecord $ProductName) | Select-Object -First 1
    $exeNew = if ($recordNew -and $recordNew.InstallLocation) { Join-Path $recordNew.InstallLocation 'classroom-companion.exe' } else { $null }
    $newInstalled = [bool]($exeNew -and (Test-Path -LiteralPath $exeNew))
    Add-Check '4.2 升级后安装登记与程序文件' $newInstalled $(Format-InstallRecord $recordNew)

    if ($newInstalled) {
        $forcedNew = Close-InstalledInstance $exeNew
        if ($forcedNew) { Write-Log '  升级程序自动启动了应用，已强制关闭。' 'Yellow' }
        $launchNew = $null
        try { $launchNew = Start-ClassroomWindow $exeNew $libraryRoot } catch { Write-Log ('  启动失败: ' + $_.Exception.Message) 'Red' }
        $newLaunchOk = [bool]($launchNew -and $launchNew.Window -and ($launchNew.Forced -or $launchNew.ExitCode -eq 0))
        Add-Check '4.3 新版启动并显示窗口' $newLaunchOk (Format-LaunchResult $launchNew)

        try {
            $countsAfterNew = Read-DatabaseCounts $databasePath
            $diffNew = @(Compare-DatabaseCounts $baselineCounts $countsAfterNew @('lessons'))
            Add-Check '4.4 新版读到 lessons' ($diffNew.Count -eq 0) ('基线 {0} → 启动后 {1}' -f (Format-DatabaseCounts $baselineCounts), (Format-DatabaseCounts $countsAfterNew))
        } catch {
            Add-Check '4.4 新版读到 lessons' $false $_.Exception.Message
        }
    } else {
        Add-Check '4.3 新版启动并显示窗口' $false '升级后未找到程序文件，跳过启动'
        Add-Check '4.4 新版读到 lessons' $false '升级后未找到程序文件，跳过启动'
    }

    # -- 步骤 5 --------------------------------------------------------------
    Write-Step 5 '对比升级前后'

    $locationOld = if ($recordOld) { $recordOld.InstallLocation } else { $null }
    $locationNew = if ($recordNew) { $recordNew.InstallLocation } else { $null }
    $rootOld = if ($recordOld) { $recordOld.Root } else { $null }
    $rootNew = if ($recordNew) { $recordNew.Root } else { $null }
    $locationSame = [bool]($locationOld -and $locationNew -and ($locationOld -ieq $locationNew))
    $rootSame = [bool]($rootOld -and $rootNew -and ($rootOld -ieq $rootNew))
    Add-Check '5.1 InstallLocation 未变' ($locationSame -and $rootSame) ('旧: {0} [{1}] → 新: {2} [{3}]' -f $locationOld, $rootOld, $locationNew, $rootNew)

    try {
        $afterFiles = Get-DataRootInventory $DataRoot
        $fileDiff = Compare-DataRootInventory $baselineFiles $afterFiles
        $detail = '升级前 {0} 个文件 → 升级后 {1} 个；缺失 {2}，内容变化 {3}，新增 {4}' -f `
            $baselineFiles.Files.Count, $afterFiles.Files.Count, $fileDiff.Missing.Count, $fileDiff.Changed.Count, $fileDiff.Added.Count
        if ($fileDiff.Missing.Count -gt 0) {
            $detail += '；缺失文件: ' + (($fileDiff.Missing | Select-Object -First 10) -join ', ')
        }
        Add-Check '5.2 DataRoot 文件未减少' ($fileDiff.Missing.Count -eq 0) $detail

        $expectedWrites = @()
        $reviewWrites = @()
        foreach ($relative in $fileDiff.Changed) {
            if ($relative -match '^(database|logs?)[\\/]' -or $relative -match '\.(db|db-wal|db-shm|log)$') {
                $expectedWrites += $relative
            } else {
                $reviewWrites += $relative
            }
        }
        if ($expectedWrites.Count -gt 0) {
            Write-Log ('  预期写入（数据库/日志，启动应用产生）: ' + (($expectedWrites | Select-Object -First 10) -join ', ')) 'DarkGray'
        }
        if ($reviewWrites.Count -gt 0) {
            Write-Log ('  待人工复核：以下非数据库/非日志文件内容发生变化 —— ' + (($reviewWrites | Select-Object -First 10) -join ', ')) 'Yellow'
        }
        if ($fileDiff.Added.Count -gt 0) {
            Write-Log ('  新增文件: ' + (($fileDiff.Added | Select-Object -First 10) -join ', ')) 'DarkGray'
        }
    } catch {
        Add-Check '5.2 DataRoot 文件未减少' $false $_.Exception.Message
    }

    try {
        $countsCompare = Read-DatabaseCounts $databasePath
        $countDiff = @(Compare-DatabaseCounts $baselineCounts $countsCompare)
        Add-Check '5.3 数据库计数一致' ($countDiff.Count -eq 0) $(if ($countDiff.Count -eq 0) { Format-DatabaseCounts $countsCompare } else { ($countDiff -join '；') })
    } catch {
        Add-Check '5.3 数据库计数一致' $false $_.Exception.Message
    }

    $versionOld = if ($recordOld) { $recordOld.DisplayVersion } else { $null }
    $versionNew = if ($recordNew) { $recordNew.DisplayVersion } else { $null }
    $expectedVersion = $to.Version
    $versionChanged = [bool]($versionOld -and $versionNew -and ($versionNew -ine $versionOld))
    $versionMatches = if ($expectedVersion) { [bool]($versionNew -and ($versionNew.Trim() -ieq $expectedVersion)) } else { $true }
    $versionDetail = '旧: {0} → 新: {1}（ToInstaller 声明: {2}）' -f $versionOld, $versionNew, $(if ($expectedVersion) { $expectedVersion } else { '未声明，仅校验已变化' })
    Add-Check '5.4 DisplayVersion 已更新' ($versionChanged -and $versionMatches) $versionDetail

    # -- 步骤 6 --------------------------------------------------------------
    Write-Step 6 '静默卸载并确认数据保留'

    $uninstaller = Get-UninstallerPath $recordNew
    if ($uninstaller -and (Test-Path -LiteralPath $uninstaller)) {
        if ($exeNew) { [void](Close-InstalledInstance $exeNew) }
        $codeUninstall = $null
        try { $codeUninstall = Invoke-Package $uninstaller @('/S') '卸载新版' } catch { Write-Log ('  卸载失败: ' + $_.Exception.Message) 'Red' }
        Add-Check '6.1 卸载新版' ($codeUninstall -eq 0) $(if ($null -eq $codeUninstall) { '启动卸载程序失败' } else { 'exit code = ' + $codeUninstall })
    } else {
        Add-Check '6.1 卸载新版' $false ('找不到卸载程序（UninstallString: {0}）' -f $(if ($recordNew) { $recordNew.UninstallString } else { '无' }))
    }

    $remaining = @(Read-InstallRecord $ProductName)
    Add-Check '6.2 安装登记已移除' ($remaining.Count -eq 0) $(if ($remaining.Count -eq 0) { 'Uninstall 键已清空' } else { ('仍存在: ' + (Format-InstallRecord $remaining[0])) })

    $dataStillThere = Test-Path -LiteralPath $DataRoot
    $countsAfterUninstall = $null
    $uninstallCountDiff = @('未读取')
    if ($dataStillThere) {
        try {
            $countsAfterUninstall = Read-DatabaseCounts $databasePath
            $uninstallCountDiff = @(Compare-DatabaseCounts $baselineCounts $countsAfterUninstall)
        } catch {
            $uninstallCountDiff = @('读取失败: ' + $_.Exception.Message)
        }
    }
    Add-Check '6.3 卸载后 DataRoot 与计数保留' ($dataStillThere -and ($uninstallCountDiff.Count -eq 0)) ('DataRoot 存在={0}；{1}' -f $dataStillThere, $(if ($uninstallCountDiff.Count -eq 0) { Format-DatabaseCounts $countsAfterUninstall } else { ($uninstallCountDiff -join '；') }))

    if ($locationSha) {
        $locationShaAfter = if (Test-Path -LiteralPath $locationFile) {
            (Get-FileHash -LiteralPath $locationFile -Algorithm SHA256).Hash.ToLowerInvariant()
        } else {
            $null
        }
        Add-Check '6.4 应用数据路径记录保留' ($locationShaAfter -eq $locationSha) ('升级前 SHA256 {0} → 卸载后 {1}' -f $locationSha.Substring(0, 12), $(if ($locationShaAfter) { $locationShaAfter.Substring(0, 12) } else { '文件缺失' }))
    }

    # -- 步骤 7 --------------------------------------------------------------
    Write-Step 7 '汇总'
} catch {
    Write-Log ''
    Write-Log ('异常终止: ' + $_.Exception.Message) 'Red'
    $script:Checks.Add([pscustomobject]@{ Name = '脚本异常'; Ok = $false; Detail = $_.Exception.Message })
} finally {
    $leftover = @(Get-ClassroomProcesses)
    if ($leftover.Count -gt 0) {
        Write-Host ('注意: 仍有 classroom-companion 进程在运行（PID: {0}），请人工确认。' -f (($leftover | ForEach-Object { $_.Id }) -join ',')) -ForegroundColor Yellow
    }
}

Complete-Run
