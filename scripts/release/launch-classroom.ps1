[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$UpdateRoot,
    [Parameter(Mandatory)][string]$TrustedPublicKey,
    [ValidateSet('Initialize','Activate','Rollback','Launch')][string]$Action = 'Launch',
    [string]$Candidate,
    [string]$LibraryRoot,
    [string]$LegacyExecutable,
    [int]$CallerPid,
    [string]$ExpectedBaseSha
)

$ErrorActionPreference = 'Stop'
$root = Get-Item -LiteralPath $UpdateRoot
if (!$root.PSIsContainer -or ($root.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'The update root must be a regular directory.'
}
$updateState = Join-Path $root.FullName 'current.json'
$verify = Join-Path $PSScriptRoot 'verify-candidate.ps1'

function Read-Slot([string]$name, [string]$expectedBase) {
    if ($name -cnotmatch '^candidate-[a-f0-9]{32}$') { throw 'Invalid program slot.' }
    $slot = Get-Item -LiteralPath (Join-Path $root.FullName $name)
    if (!$slot.PSIsContainer -or ($slot.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'The program slot must be a regular directory.'
    }
    $receiptFile = Join-Path $slot.FullName 'verified.json'
    $receipt = Get-Content -LiteralPath $receiptFile -Raw | ConvertFrom-Json
    $payload = Join-Path $slot.FullName 'payload'
    $verified = & $verify -PayloadRoot $payload -Manifest (Join-Path $slot.FullName 'manifest.json') `
        -Signature (Join-Path $slot.FullName 'manifest.sig') -TrustedPublicKey $TrustedPublicKey -ExpectedBaseSha $expectedBase
    if ($receipt.source_sha -cne $verified.SourceSha -or $receipt.version -cne $verified.Version -or
        $receipt.data_schema -ne $verified.DataSchema -or $receipt.base_sha -cne $verified.BaseSha -or
        $verified.DataContract -cnotmatch '^[a-z0-9][a-z0-9.-]{0,63}$') {
        throw 'The slot lacks a matching receipt and signed data compatibility contract.'
    }
    [pscustomobject]@{
        id=$name; base=$verified.BaseSha; source=$verified.SourceSha
        schema=$verified.DataSchema; contract=$verified.DataContract
        executable=(Join-Path $payload 'classroom-companion.exe')
    }
}

function Confirm-Library([object]$slot, [string]$library, [switch]$RequireIdle) {
    $folder = Get-Item -LiteralPath $library
    $db = Get-Item -LiteralPath (Join-Path $folder.FullName 'database/classroom.db')
    if (!$folder.PSIsContainer -or $db.PSIsContainer -or
        ($db.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Invalid classroom library.' }
    $mode = if ($RequireIdle) { '--candidate-check-idle-library' } else { '--candidate-check-library' }
    # `Start-Process -PassThru` does not populate `ExitCode` for a windows-subsystem
    # child under Windows PowerShell 5.1 — it reads as empty, and empty compares
    # unequal to 0, so every compatible library was reported incompatible.
    # `Process.Start` keeps a handle with the right access and reads it correctly.
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $slot.executable
    $psi.Arguments = '{0} {1} "{2}"' -f $mode, $slot.schema, $db.FullName
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $check = [System.Diagnostics.Process]::Start($psi)
    if (!$check.WaitForExit(30000)) {
        try { $check.Kill() } catch {}
        throw 'The library compatibility check timed out.'
    }
    $check.WaitForExit()
    $exitCode = $check.ExitCode
    $check.Dispose()
    if ($exitCode -ne 0) {
        throw 'The library is incompatible or has unfinished jobs. Keep the current library and finish queued tasks before switching.'
    }
}

function Select-Slot([object]$slot) {
    @{id=$slot.id; base=$slot.base; source=$slot.source; schema=$slot.schema; contract=$slot.contract}
}

function Write-Selection([object]$state) {
    $temporary = Join-Path $root.FullName ('selection-' + [guid]::NewGuid().ToString('N') + '.tmp')
    $bytes = [Text.UTF8Encoding]::new($false).GetBytes(($state | ConvertTo-Json -Depth 6))
    $stream = [IO.File]::Open($temporary, 'CreateNew', 'Write', 'None')
    try {
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush($true)
    } finally { $stream.Dispose() }
    if ([IO.File]::Exists($updateState)) {
        [IO.File]::Replace($temporary, $updateState, [NullString]::Value)
    } else {
        [IO.File]::Move($temporary, $updateState)
    }
}

function Confirm-Closed([string]$legacy) {
    $prefix = $root.FullName.TrimEnd('\','/') + '\'
    $entry = Join-Path $root.Parent.FullName 'classroom-companion.exe'
    foreach ($process in Get-Process -Name classroom-companion -ErrorAction SilentlyContinue) {
        # A prior launcher can exit while its GUI is still running. Fail closed.
        if (!$process.HasExited) {
            $path = $process.Path
            if ($CallerPid -and $Action -eq 'Launch' -and $process.Id -eq $CallerPid -and
                $root.Name -ieq 'updater' -and $path -ieq $entry -and $path -ieq $legacy) {
                continue
            }
            if (!$path -or $path.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) -or
                ($legacy -and $path.Equals($legacy, [StringComparison]::OrdinalIgnoreCase))) {
                throw 'Close the enrolled AI Classroom Companion before using the program slots.'
            }
        }
    }
}

$lock = [IO.File]::Open((Join-Path $root.FullName 'update.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
try {
    if ($Action -eq 'Initialize') {
        if (Test-Path -LiteralPath $updateState) { throw 'The launcher already has an active slot.' }
        $legacy = if ($LegacyExecutable) { (Get-Item -LiteralPath $LegacyExecutable).FullName }
        if ($root.Name -ieq 'updater' -and
            (Test-Path -LiteralPath (Join-Path $root.Parent.FullName 'classroom-companion.exe'))) {
            $entry = Join-Path $root.Parent.FullName 'classroom-companion.exe'
            $installedKey = Join-Path $root.FullName 'trusted-public.xml'
            if ($legacy -ine $entry -or (Get-Item -LiteralPath $TrustedPublicKey).FullName -ine $installedKey) {
                throw 'For a managed desktop shortcut, enroll the installed executable and place the approved public key at updater/trusted-public.xml.'
            }
        }
        Confirm-Closed $legacy
        $current = Read-Slot $Candidate $ExpectedBaseSha
        $library = (Get-Item -LiteralPath $LibraryRoot).FullName
        Confirm-Library $current $library -RequireIdle
        Write-Selection @{format=1; library=$library; legacy=$legacy; active=(Select-Slot $current); previous=$null}
        return
    }
    $state = Get-Content -LiteralPath $updateState -Raw | ConvertFrom-Json
    if ($state.format -ne 1 -or ![IO.Path]::IsPathRooted([string]$state.library)) {
        throw 'The launcher selection is invalid.'
    }
    Confirm-Closed $state.legacy
    $current = if ($Action -eq 'Rollback') { $state.active } else { Read-Slot $state.active.id $state.active.base }
    if ($Action -eq 'Launch') {
        Confirm-Library $current $state.library
        $oldLibrary = $env:CLASSROOM_DATA
        try {
            $env:CLASSROOM_DATA = $state.library
            # 捕获 stderr：companion 失败时会写一句具体原因，不 redirected 就只剩退出码。
            $companionLog = Join-Path ([IO.Path]::GetTempPath()) ('classroom-companion-' + [guid]::NewGuid().ToString('N') + '.log')
            # Same exit-code caveat as the compatibility check above: this is a
            # windows-subsystem binary, so `Start-Process -Wait` reads an empty
            # code under Windows PowerShell 5.1.
            $psi = New-Object System.Diagnostics.ProcessStartInfo
            $psi.FileName = $current.executable
            $psi.UseShellExecute = $false
            $psi.RedirectStandardError = $true
            $psi.CreateNoWindow = $false
            $process = [System.Diagnostics.Process]::Start($psi)
            $stderrTask = $process.StandardError.ReadToEndAsync()
            $process.WaitForExit()
            $exitCode = $process.ExitCode
            $stderrText = [string]$stderrTask.Result
            $process.Dispose()
            if ($stderrText) {
                [IO.File]::WriteAllText($companionLog, $stderrText)
            }
            if ($exitCode -ne 0) {
                $detail = Get-Content -LiteralPath $companionLog -Raw -ErrorAction SilentlyContinue
                if ($detail) { throw "AI Classroom Companion exited with status ${exitCode}: $detail" }
                throw "AI Classroom Companion exited with status $exitCode."
            }
            Remove-Item -LiteralPath $companionLog -Force -ErrorAction SilentlyContinue
        } finally { $env:CLASSROOM_DATA = $oldLibrary }
        return
    }
    $target = if ($Action -eq 'Activate') {
        Read-Slot $Candidate $current.source
    } else {
        if (!$state.previous) { throw 'No previous program slot has been recorded.' }
        Read-Slot $state.previous.id $state.previous.base
    }
    if ($target.id -eq $current.id -or $target.contract -cne $current.contract -or $target.schema -ne $current.schema) {
        throw 'This program switch requires a matching signed data contract and database schema. Keep the current classroom library and use a compatible build.'
    }
    Confirm-Library $target $state.library -RequireIdle
    Write-Selection @{
        format=1; library=$state.library; legacy=$state.legacy
        active=(Select-Slot $target)
        previous=(Select-Slot $current)
    }
} finally { $lock.Dispose() }
