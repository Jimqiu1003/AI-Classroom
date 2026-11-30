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
    # CI 上等于什么也没说。写到临时文件再读回来。
    $healthLog = Join-Path $staging 'health-check.log'
    $child = Start-Process -FilePath $exe -ArgumentList ('--candidate-health-check {0} "{1}"' -f $stagedCandidate.DataSchema, $snapshot.FullName) -WindowStyle Hidden -PassThru -RedirectStandardError $healthLog
    if (!$child.WaitForExit(120000)) {
        if (!$child.HasExited) { $child.Kill() }
        throw 'The candidate health check timed out.'
    }
    if ($child.ExitCode -ne 0) {
        $detail = if (Test-Path -LiteralPath $healthLog) {
            (Get-Content -LiteralPath $healthLog -Raw).Trim()
        } else { '' }
        if ($detail) { throw "Candidate health check failed with exit $($child.ExitCode): $detail" }
        throw "Candidate health check failed with exit $($child.ExitCode)."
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
