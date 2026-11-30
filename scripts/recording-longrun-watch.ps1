# 长跑期间采样内存与句柄。
#
# 任务书 §13 要求「内存占用不随录音时长持续增长」。测试本身只断言帧数与文件大小，
# 内存必须在进程外看——从进程内部读自己的工作集会被分配器影响，而且一旦泄漏到
# 崩溃就什么也没留下。
#
# 用法（和长跑测试并行跑）：
#   pwsh -File scripts/recording-longrun-watch.ps1 -Minutes 92 -Out longrun.csv
#
# 输出 CSV：秒数,工作集MB,私有MB,句柄数,CPU秒

param(
    [int]$Minutes = 92,
    [string]$Out = "recording-longrun.csv",
    [int]$EverySeconds = 30
)

$deadline = (Get-Date).AddMinutes($Minutes)
$start = Get-Date
"seconds,working_set_mb,private_mb,handles,cpu_seconds" | Set-Content -LiteralPath $Out -Encoding utf8

$samples = @()
while ((Get-Date) -lt $deadline) {
    # 长跑测试的进程名是 classroom-companion（cargo test 会拉起测试二进制，
    # 但 --bin 测试的实际进程名是 classroom-companion）。
    $procs = Get-Process -Name 'classroom-companion' -ErrorAction SilentlyContinue
    foreach ($p in $procs) {
        $elapsed = [int]((Get-Date) - $start).TotalSeconds
        $ws = [math]::Round($p.WorkingSet64 / 1MB, 1)
        $private = [math]::Round($p.PrivateMemorySize64 / 1MB, 1)
        $handles = $p.HandleCount
        $cpu = [math]::Round($p.CPU, 1)
        "$elapsed,$ws,$private,$handles,$cpu" | Add-Content -LiteralPath $Out -Encoding utf8
        $samples += [pscustomobject]@{ Seconds = $elapsed; WorkingSet = $ws; Private = $private; Handles = $handles }
    }
    Start-Sleep -Seconds $EverySeconds
}

# 汇总：比较前四分之一与后四分之一。只看首尾会被冷启动和收尾影响。
if ($samples.Count -ge 8) {
    $quarter = [int]($samples.Count / 4)
    $first = $samples[0..($quarter - 1)]
    $last = $samples[($samples.Count - $quarter)..($samples.Count - 1)]
    $firstAvg = ($first | Measure-Object -Property WorkingSet -Average).Average
    $lastAvg = ($last | Measure-Object -Property WorkingSet -Average).Average
    $growth = $lastAvg - $firstAvg
    $percent = if ($firstAvg -gt 0) { $growth / $firstAvg * 100 } else { 0 }

    "`n=== 内存趋势 ==="
    "  前段均值: {0:N1} MB" -f $firstAvg
    "  后段均值: {0:N1} MB" -f $lastAvg
    "  增长: {0:N1} MB ({1:N1}%)" -f $growth, $percent
    $handlesFirst = ($first | Measure-Object -Property Handles -Average).Average
    $handlesLast = ($last | Measure-Object -Property Handles -Average).Average
    "  句柄: {0:N0} → {1:N0}" -f $handlesFirst, $handlesLast

    # 90 分钟里增长 20% 以上就不像"固定缓冲"了，值得看一眼。
    if ($percent -gt 20) {
        "`n  ⚠ 增长超过 20%，需要检查是否有东西在累积"
    } else {
        "`n  增长在合理范围（固定缓冲的表现）"
    }
}
"Samples: $($samples.Count) -> $Out"
