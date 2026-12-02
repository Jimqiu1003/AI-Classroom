[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$UpdateRoot,
    [Parameter(Mandatory)][string]$PayloadRoot,
    [Parameter(Mandatory)][string]$Manifest,
    [Parameter(Mandatory)][string]$Signature,
    [Parameter(Mandatory)][string]$TrustedPublicKey,
    [Parameter(Mandatory)][string]$ExpectedBaseSha,
    [Parameter(Mandatory)][string]$DatabaseSnapshot
)

$ErrorActionPreference = 'Stop'
# A failure inside this script used to surface only as a message, with no line
# number and no context — so a null-reference read as "the candidate is bad".
# Rethrow with the location attached; the success path is unchanged.
trap {
    $where = if ($_.InvocationInfo) { " (line $($_.InvocationInfo.ScriptLineNumber): $($_.InvocationInfo.Line.Trim()))" } else { '' }
    throw "$($_.Exception.Message)$where"
}
$verify = Join-Path $PSScriptRoot 'verify-candidate.ps1'
$parameters = @{
    PayloadRoot=$PayloadRoot; Manifest=$Manifest; Signature=$Signature
    TrustedPublicKey=$TrustedPublicKey; ExpectedBaseSha=$ExpectedBaseSha
}
$candidate = & $verify @parameters

$root = Get-Item -LiteralPath $UpdateRoot
if (!$root.PSIsContainer -or ($root.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'The update root must be a regular directory.'
}
$snapshot = Get-Item -LiteralPath $DatabaseSnapshot
if ($snapshot.PSIsContainer -or ($snapshot.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
    (Test-Path -LiteralPath ($snapshot.FullName + '-wal')) -or
    (Test-Path -LiteralPath ($snapshot.FullName + '-shm'))) {
    throw 'Supply an independent, self-contained SQLite snapshot.'
}

$lock = [IO.File]::Open((Join-Path $root.FullName 'update.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
try {
    $staging = Join-Path $root.FullName ('candidate-' + [guid]::NewGuid().ToString('N'))
    $payload = Join-Path $staging 'payload'
    New-Item -ItemType Directory -Path $payload | Out-Null
    foreach ($entry in Get-ChildItem -LiteralPath $PayloadRoot -Force) {
        Copy-Item -LiteralPath $entry.FullName -Destination $payload -Recurse -Force
    }
    $parameters.PayloadRoot = $payload
    $parameters.Manifest = Join-Path $staging 'manifest.json'
    $parameters.Signature = Join-Path $staging 'manifest.sig'
    Copy-Item -LiteralPath $Manifest -Destination $parameters.Manifest
    Copy-Item -LiteralPath $Signature -Destination $parameters.Signature
    $stagedCandidate = & $verify @parameters
    if ($stagedCandidate.SourceSha -cne $candidate.SourceSha -or
        $stagedCandidate.Version -cne $candidate.Version -or
        $stagedCandidate.DataSchema -ne $candidate.DataSchema -or
        $stagedCandidate.DataContract -cne $candidate.DataContract) {
        throw 'The candidate changed while staging.'
    }
    $exe = Join-Path $payload 'classroom-companion.exe'
    # 健康检查失败时它会在 stderr 写一句具体原因。不重定向就会丢掉——只报一个退出码，
    # CI 上等于什么也没说。
    #
    # 用 `[Diagnostics.Process]::Start` 而不是 `Start-Process -PassThru`：
    # 对 GUI 子系统的可执行文件，Windows PowerShell 5.1 下的 `-PassThru` 拿不到
    # `ExitCode`（读出来是空值），于是每一次健康检查都被判成失败，而真正的错误
    # 信息被埋在一条 "exit ." 里。`Process.Start` 持有完整权限的进程句柄，
    # 两个宿主版本都能读到真实退出码。
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $exe
    $psi.Arguments = '--candidate-health-check {0} "{1}"' -f $stagedCandidate.DataSchema, $snapshot.FullName
    $psi.UseShellExecute = $false
    $psi.RedirectStandardError = $true
    $psi.RedirectStandardOutput = $true
    $psi.CreateNoWindow = $true
    $child = [System.Diagnostics.Process]::Start($psi)
    # 先挂上读取再等退出：只写一行时不会有死锁，但顺序反了就是一次静默挂起。
    $stderrTask = $child.StandardError.ReadToEndAsync()
    $stdoutTask = $child.StandardOutput.ReadToEndAsync()
    if (!$child.WaitForExit(120000)) {
        try { $child.Kill() } catch {}
        throw 'The candidate health check timed out.'
    }
    $child.WaitForExit()
    # Read the code BEFORE Dispose: disposing releases the handle that `ExitCode`
    # is read through, and the value silently becomes empty afterwards.
    $exitCode = $child.ExitCode
    $detail = ([string]$stderrTask.Result).Trim()
    $child.Dispose()
    [void]$stdoutTask
    if ($exitCode -ne 0) {
        if ($detail) { throw "Candidate health check failed with exit ${exitCode}: $detail" }
        throw "Candidate health check failed with exit $exitCode."
    }
    $receipt = [ordered]@{
        version=$stagedCandidate.Version; source_sha=$stagedCandidate.SourceSha; base_sha=$stagedCandidate.BaseSha
        data_schema=$stagedCandidate.DataSchema; staged_at=[DateTimeOffset]::UtcNow.ToString('o')
    }
    $temporary = Join-Path $staging 'verified.json.tmp'
    [IO.File]::WriteAllText($temporary, ($receipt | ConvertTo-Json))
    [IO.File]::Move($temporary, (Join-Path $staging 'verified.json'))
    Get-Item -LiteralPath $staging
} finally {
    $lock.Dispose()
}
