#Requires -Version 7.0
<#
.SYNOPSIS
    发布前敏感信息审计：扫描课堂库日志、SQLite 数据库与前端构建产物。

.DESCRIPTION
    检查 OpenAI/DeepSeek、GitHub、AWS、Google 令牌，Authorization Bearer 头，
    Windows 用户绝对路径泄漏，以及 -Names 指定的人名。
    命中时输出「文件 + 行号/字节偏移 + 脱敏片段」。

    退出码：有未忽略命中 1；无命中 0；用法或参数错误 2。

.PARAMETER Root
    课堂库目录，需含 logs/ 与 database/。由 location.json / CLASSROOM_DATA 解析得到，不要写死。

.PARAMETER DistPath
    可选。前端构建产物目录（如 apps/desktop/dist），逐个扫描文本文件。

.PARAMETER Names
    可选。额外需要检查的人名，命中即报告（脱敏为首字 + ***）。

.PARAMETER Baseline
    可选。已知无害命中清单，每行「路径通配符 脱敏片段」，见 README.md。

.EXAMPLE
    pwsh -File scripts/audit/scan-secrets.ps1 -Root $env:CLASSROOM_DATA -DistPath apps/desktop/dist

.EXAMPLE
    pwsh -File scripts/audit/scan-secrets.ps1 -Root X:\library -Baseline scripts/audit/known-hits.txt
#>
[CmdletBinding()]
param(
    [string]$Root,
    [string]$DistPath,
    [string[]]$Names,
    [string]$Baseline
)

$ErrorActionPreference = 'Stop'

$Script:MaxHitsPerFile = 200
$Script:MaxDbScanBytes = 268435456
# 输出长度只对令牌类有意义；Bearer、路径、人名的长度本身也会泄漏信息量。
$Script:LengthRules = @('openai', 'github', 'github-pat', 'aws', 'google')
$Script:TextExtensions = @(
    '.js', '.mjs', '.cjs', '.css', '.html', '.htm', '.json', '.map',
    '.txt', '.svg', '.xml', '.ts', '.jsx', '.tsx', '.vue'
)

function Show-Usage {
    @'
用法：
  pwsh -File scripts/audit/scan-secrets.ps1 -Root <课堂库> [-DistPath <前端产物>] [-Names <人名...>] [-Baseline <清单>]

参数：
  -Root      必填。课堂库目录（含 logs/、database/classroom.db）。
  -DistPath  可选。前端构建产物目录，逐个扫描文本文件。
  -Names     可选。额外检查的人名，可传多个：-Names 张三,李四
  -Baseline  可选。已知无害命中清单，每行「路径通配符 脱敏片段」，# 开头为注释。

检测项：
  OpenAI/DeepSeek sk- 令牌、GitHub gh*_/github_pat_、AWS AKIA、Google AIza、
  Authorization: Bearer 令牌、C:\Users\<真实用户> 绝对路径、-Names 指定人名。

退出码：有命中 1；无命中 0；参数错误 2。
'@
}

# ---------------------------------------------------------------- 检测规则

# Capture=true 时取第 1 组作为命中片段与定位起点（Bearer / 路径）。
# Literals 是匹配的必要子串：先用 IndexOf 预筛，缺失就跳过该正则（大二进制文件提速约百倍）。
$Script:Rules = [Collections.Generic.List[object]]::new()
foreach ($rule in @(
        @{ Id = 'openai'; Label = 'OpenAI/DeepSeek 令牌'; Pattern = 'sk-[A-Za-z0-9_-]{20,}'; Capture = $false; Literals = @('sk-') }
        @{ Id = 'github'; Label = 'GitHub 令牌'; Pattern = 'gh[pousr]_[A-Za-z0-9]{30,}'; Capture = $false; Literals = @('ghp_', 'gho_', 'ghu_', 'ghs_', 'ghr_') }
        @{ Id = 'github-pat'; Label = 'GitHub 细粒度令牌'; Pattern = 'github_pat_[A-Za-z0-9_]{25,}'; Capture = $false; Literals = @('github_pat_') }
        @{ Id = 'aws'; Label = 'AWS Access Key Id'; Pattern = 'AKIA[0-9A-Z]{16}'; Capture = $false; Literals = @('AKIA') }
        @{ Id = 'google'; Label = 'Google API Key'; Pattern = 'AIza[0-9A-Za-z_-]{35}'; Capture = $false; Literals = @('AIza') }
        @{ Id = 'bearer'; Label = 'Authorization Bearer'; Pattern = '(?i)Authorization["'']?\s*:\s*["'']?Bearer\s+([A-Za-z0-9_\-\.~\+/]{8,}={0,2})'; Capture = $true; Literals = @('earer') }
        @{ Id = 'winpath'; Label = 'Windows 用户绝对路径'; Pattern = '(?i)\b[A-Za-z]:\\{1,2}Users\\{1,2}([^\\\s"'',;:*?<>|%{}$]+)'; Capture = $true; Literals = @('Users') }
    )) { $Script:Rules.Add($rule) }

$Script:ExtraNames = @()
if ($Names) {
    $Script:ExtraNames = @($Names | Where-Object { $_ -and $_.Trim() })
    if ($Script:ExtraNames.Count -gt 0) {
        $alternation = ($Script:ExtraNames | ForEach-Object { [regex]::Escape($_) }) -join '|'
        $Script:Rules.Add(@{ Id = 'name'; Label = '人名'; Pattern = $alternation; Capture = $false; Literals = $Script:ExtraNames })
    }
}

function Test-RuleApplies([string]$Text, [object]$Rule) {
    foreach ($literal in $Rule.Literals) {
        if ($Text.IndexOf($literal, [StringComparison]::OrdinalIgnoreCase) -ge 0) { return $true }
    }
    return $false
}

function Get-MaskedValue([string]$id, [string]$raw) {
    switch ($id) {
        'bearer' { return 'Bearer ***' }
        'winpath' { return 'C:\Users\***' }
        'name' { if ($raw.Length -le 1) { return '***' } else { return $raw.Substring(0, 1) + '***' } }
        default {
            if ($raw.Length -le 8) { return '***' }
            return $raw.Substring(0, 3) + '***' + $raw.Substring($raw.Length - 4)
        }
    }
}

function Find-HitsInText([string]$Text) {
    $hits = [Collections.Generic.List[object]]::new()
    foreach ($rule in $Script:Rules) {
        if (-not (Test-RuleApplies $Text $rule)) { continue }
        foreach ($m in [regex]::Matches($Text, $rule.Pattern)) {
            if ($rule.Capture) { $raw = $m.Groups[1].Value; $index = $m.Groups[1].Index }
            else { $raw = $m.Value; $index = $m.Index }
            if (-not $raw) { continue }
            if ($rule.Id -eq 'winpath' -and ($raw -match '^[.\*]*$' -or $raw.Length -lt 2)) { continue }

            # 同一片段只报一次：被已记录范围包含的匹配跳过（如 Bearer 里嵌套的 sk-）
            $spanStart = $m.Index
            $spanEnd = $m.Index + $m.Length
            $contained = $false
            foreach ($h in $hits) {
                if ($spanStart -ge $h.SpanStart -and $spanEnd -le $h.SpanEnd) { $contained = $true; break }
            }
            if ($contained) { continue }

            $hits.Add([pscustomobject]@{
                    Id         = $rule.Id
                    Mask       = Get-MaskedValue $rule.Id $raw
                    Length     = $raw.Length
                    ShowLength = $Script:LengthRules -contains $rule.Id
                    Index      = $index
                    SpanStart  = $spanStart
                    SpanEnd    = $spanEnd
                })
        }
    }
    # 同行多处命中按位置先后输出
    return @($hits | Sort-Object Index)
}

# ---------------------------------------------------------------- 基线

$Script:BaselineEntries = [Collections.Generic.List[object]]::new()
function Import-BaselineFile([string]$Path) {
    $lineNo = 0
    foreach ($line in [IO.File]::ReadAllLines($Path)) {
        $lineNo++
        $trimmed = $line.Trim()
        if (-not $trimmed -or $trimmed.StartsWith('#')) { continue }
        $parts = $trimmed -split '\s+', 2
        if ($parts.Count -lt 2) {
            Write-Output "[警告] 基线第 $lineNo 行格式无效（需「路径通配符 脱敏片段」）：$trimmed"
            continue
        }
        $Script:BaselineEntries.Add([pscustomobject]@{ Path = $parts[0]; Mask = $parts[1].Trim() })
    }
}

function Test-BaselineSuppressed([string]$Relative, [string]$Mask) {
    foreach ($entry in $Script:BaselineEntries) {
        if ($Relative -like $entry.Path -and ($entry.Mask -eq '*' -or $entry.Mask -eq $Mask)) { return $true }
    }
    return $false
}

# ---------------------------------------------------------------- 扫描

$Script:Results = [Collections.Generic.List[object]]::new()
$Script:FileCounts = @{}
$Script:Notes = [Collections.Generic.List[string]]::new()

function Add-Result([string]$Group, [string]$Relative, [string]$Locator, [object]$Hit) {
    $Script:Results.Add([pscustomobject]@{
            Group      = $Group
            Relative   = $Relative
            Locator    = $Locator
            Mask       = $Hit.Mask
            Length     = $Hit.Length
            ShowLength = $Hit.ShowLength
            Suppressed = Test-BaselineSuppressed $Relative $Hit.Mask
        })
}

function Get-RelativePath([string]$Base, [string]$FullPath) {
    return ([IO.Path]::GetRelativePath($Base, $FullPath) -replace '\\', '/')
}

function Invoke-LineScan([string]$Group, [string]$Path, [string]$Relative, [switch]$WithColumn) {
    $Script:FileCounts[$Group] = 1 + [int]$Script:FileCounts[$Group]
    $count = 0
    $truncated = $false
    $reader = [IO.StreamReader]::new($Path, [Text.UTF8Encoding]::new($false), $true)
    try {
        $lineNo = 0
        while ($null -ne ($line = $reader.ReadLine())) {
            $lineNo++
            foreach ($hit in (Find-HitsInText $line)) {
                if ($count -ge $Script:MaxHitsPerFile) { $truncated = $true; break }
                $count++
                $locator = "${Relative}:$lineNo"
                if ($WithColumn -and $line.Length -gt 500) { $locator = "${Relative}:$lineNo 列 $($hit.Index)" }
                Add-Result $Group $Relative $locator $hit
            }
            if ($truncated) { break }
        }
    } finally {
        $reader.Dispose()
    }
    if ($truncated) { $Script:Notes.Add("${Relative} 命中过多，仅报告前 $Script:MaxHitsPerFile 条") }
}

function Read-PrefixBytes([string]$Path, [long]$MaxBytes) {
    $stream = [IO.File]::Open($Path, 'Open', 'Read', 'Read')
    try {
        $length = [Math]::Min($stream.Length, $MaxBytes)
        if ($length -le 0) { return [byte[]]::new(0) }
        $buffer = [byte[]]::new([int]$length)
        $read = 0
        while ($read -lt $length) {
            $n = $stream.Read($buffer, $read, [int]($length - $read))
            if ($n -le 0) { break }
            $read += $n
        }
        if ($read -lt $length -and $read -gt 0) { return $buffer[0..($read - 1)] }
        return $buffer
    } finally {
        $stream.Dispose()
    }
}

function Invoke-ByteScan([string]$Group, [string]$Path, [string]$Relative) {
    $Script:FileCounts[$Group] = 1 + [int]$Script:FileCounts[$Group]
    $info = Get-Item -LiteralPath $Path
    if ($info.Length -gt $Script:MaxDbScanBytes) {
        $Script:Notes.Add("${Relative} 共 $([Math]::Round($info.Length / 1MB, 1)) MB，只扫描前 $([Math]::Round($Script:MaxDbScanBytes / 1MB)) MB")
    }
    $bytes = Read-PrefixBytes $Path $Script:MaxDbScanBytes
    if ($bytes.Length -eq 0) { return }
    # Latin1 保持 1 字节 = 1 字符，正则命中下标即文件字节偏移。
    $text = [Text.Encoding]::Latin1.GetString($bytes)
    $count = 0
    foreach ($hit in (Find-HitsInText $text)) {
        if ($count -ge $Script:MaxHitsPerFile) {
            $Script:Notes.Add("${Relative} 命中过多，仅报告前 $Script:MaxHitsPerFile 条")
            break
        }
        $count++
        Add-Result $Group $Relative "${Relative}:偏移 $($hit.Index)" $hit
    }
}

# ---------------------------------------------------------------- 主流程

if (-not $Root) {
    Show-Usage
    exit 2
}

if (-not (Test-Path -LiteralPath $Root -PathType Container)) {
    Write-Output "[错误] 课堂库目录不存在：$Root"
    Show-Usage
    exit 2
}
$rootFull = (Resolve-Path -LiteralPath $Root).ProviderPath

if ($Baseline) {
    if (-not (Test-Path -LiteralPath $Baseline -PathType Leaf)) {
        Write-Output "[错误] 基线清单不存在：$Baseline"
        exit 2
    }
    Import-BaselineFile (Resolve-Path -LiteralPath $Baseline).ProviderPath
}

$distFull = $null
if ($DistPath) {
    if (-not (Test-Path -LiteralPath $DistPath -PathType Container)) {
        Write-Output "[错误] 前端产物目录不存在：$DistPath"
        exit 2
    }
    $distFull = (Resolve-Path -LiteralPath $DistPath).ProviderPath
}

Write-Output "[扫描] 课堂库：$rootFull"
if ($distFull) { Write-Output "[扫描] 前端产物：$distFull" }
if ($Script:ExtraNames.Count) { Write-Output "[扫描] 额外人名：$($Script:ExtraNames -join '、')" }
if ($Script:BaselineEntries.Count) { Write-Output "[扫描] 基线清单：$($Script:BaselineEntries.Count) 条" }

# 1) logs/*.jsonl
$logsDir = Join-Path $rootFull 'logs'
if (-not (Test-Path -LiteralPath $logsDir -PathType Container)) {
    $Script:Notes.Add('logs/ 目录不存在，已跳过日志扫描')
} else {
    $Script:FileCounts['logs'] = 0
    $logFiles = @(Get-ChildItem -LiteralPath $logsDir -Filter '*.jsonl' -File -ErrorAction SilentlyContinue |
            Sort-Object Name)
    if ($logFiles.Count -eq 0) { $Script:Notes.Add('logs/ 下没有 *.jsonl 文件') }
    foreach ($file in $logFiles) {
        Invoke-LineScan -Group 'logs' -Path $file.FullName -Relative (Get-RelativePath $rootFull $file.FullName)
    }
}

# 2) database/classroom.db
$dbPath = Join-Path (Join-Path $rootFull 'database') 'classroom.db'
if (Test-Path -LiteralPath $dbPath -PathType Leaf) {
    Invoke-ByteScan -Group 'database' -Path $dbPath -Relative (Get-RelativePath $rootFull $dbPath)
} else {
    $Script:Notes.Add('database/classroom.db 不存在，已跳过数据库扫描')
}

# 3) dist/**
if ($distFull) {
    $Script:FileCounts['dist'] = 0
    $distFiles = @(Get-ChildItem -LiteralPath $distFull -Recurse -File -ErrorAction SilentlyContinue |
            Where-Object { $Script:TextExtensions -contains $_.Extension.ToLowerInvariant() } |
            Sort-Object FullName)
    foreach ($file in $distFiles) {
        Invoke-LineScan -Group 'dist' -Path $file.FullName -Relative ('dist/' + (Get-RelativePath $distFull $file.FullName)) -WithColumn
    }
}

# ---------------------------------------------------------------- 报告

$groupLabels = [ordered]@{
    'logs'     = 'logs/*.jsonl'
    'database' = 'database/classroom.db'
    'dist'     = 'dist/**'
}

foreach ($group in $groupLabels.Keys) {
    if (-not $Script:FileCounts.ContainsKey($group)) { continue }
    $fileCount = [int]$Script:FileCounts[$group]
    $groupHits = @($Script:Results | Where-Object { $_.Group -eq $group })
    if ($groupHits.Count -eq 0) {
        Write-Output "[干净] $($groupLabels[$group])（$fileCount 个文件）"
        continue
    }
    foreach ($hit in $groupHits) {
        if ($hit.Suppressed) {
            Write-Output "[基线] $($hit.Locator)  $($hit.Mask)（已按基线忽略）"
        } elseif ($hit.ShowLength) {
            Write-Output "[命中] $($hit.Locator)  $($hit.Mask)（长度 $($hit.Length)）"
        } else {
            Write-Output "[命中] $($hit.Locator)  $($hit.Mask)"
        }
    }
}

$unssup = @($Script:Results | Where-Object { -not $_.Suppressed }).Count
$suppressed = @($Script:Results | Where-Object { $_.Suppressed }).Count

foreach ($note in $Script:Notes) { Write-Output "[注意] $note" }

if ($unssup -gt 0) {
    Write-Output "[结论] 发现 $unssup 处敏感信息（另有 $suppressed 处已按基线忽略），退出码 1"
    exit 1
}
Write-Output "[结论] 未发现敏感信息（$suppressed 处已按基线忽略），退出码 0"
exit 0
