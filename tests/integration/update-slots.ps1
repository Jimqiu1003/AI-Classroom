[CmdletBinding()]
param([Parameter(Mandatory)][string]$BuildDirectory)

$ErrorActionPreference = 'Stop'
$releaseScripts = Join-Path $PSScriptRoot '../../scripts/release'
$root = Join-Path ([IO.Path]::GetTempPath()) ('classroom-update-qa-' + [guid]::NewGuid().ToString('N'))
$library = Join-Path $root 'synthetic library'
$database = Join-Path $library 'database/classroom.db'
$snapshot = Join-Path $root 'snapshot.db'
$launcherInstall = Join-Path $root 'launcher install'
$update = Join-Path $launcherInstall 'updater'
$payload = Join-Path $root 'payload'
New-Item -ItemType Directory -Path (Split-Path $database),$update,$payload | Out-Null
foreach ($path in @('classroom-companion.exe','worker.py','cloud_api.py','runtime')) {
    Copy-Item -LiteralPath (Join-Path $BuildDirectory $path) -Destination $payload -Recurse
}
$entry = Join-Path $launcherInstall 'classroom-companion.exe'
Copy-Item -LiteralPath (Join-Path $BuildDirectory 'classroom-companion.exe') -Destination $entry
foreach ($script in @('launch-classroom.ps1','verify-candidate.ps1')) {
    Copy-Item -LiteralPath (Join-Path $releaseScripts $script) -Destination $update
}
$python = Join-Path $payload 'runtime/python.exe'
$fixture = Join-Path $root 'database-fixture.py'
@'
import json
from pathlib import Path
import sqlite3
import sys

path, operation = sys.argv[1:3]
with sqlite3.connect(path) as db:
    if operation == "init":
        db.executescript("""
            PRAGMA user_version = 4;
            CREATE TABLE lessons (id TEXT PRIMARY KEY, data TEXT NOT NULL);
            CREATE TABLE jobs (lesson TEXT PRIMARY KEY);
            CREATE TABLE courses (name TEXT PRIMARY KEY);
            CREATE TABLE source_imports (batch TEXT, lesson TEXT, asset TEXT PRIMARY KEY, extension TEXT);
            CREATE TABLE removed_lessons (id TEXT PRIMARY KEY, data TEXT, removed_at TEXT);
            CREATE TABLE job_queue_order (lesson TEXT PRIMARY KEY, priority INTEGER, queued_at INTEGER);
            CREATE TABLE cloud_requests (
                sent_at TEXT DEFAULT CURRENT_TIMESTAMP, model TEXT, usage TEXT,
                text_chars INTEGER, images INTEGER, attempt_id TEXT, retry_of TEXT,
                attempt_no INTEGER NOT NULL DEFAULT 1, state TEXT NOT NULL DEFAULT 'succeeded',
                stage TEXT NOT NULL DEFAULT 'tutor', provider TEXT, request_fingerprint TEXT,
                error_class TEXT, error_http INTEGER, finished_at TEXT);
            CREATE UNIQUE INDEX cloud_attempt_id
                ON cloud_requests(attempt_id) WHERE attempt_id IS NOT NULL;
            CREATE INDEX cloud_attempt_open ON cloud_requests(state, sent_at);
        """)
    elif operation == "enqueue":
        db.execute("INSERT INTO jobs VALUES ('queued')")
    elif operation == "dequeue":
        db.execute("DELETE FROM jobs WHERE lesson = 'queued'")
    elif operation == "write":
        db.execute("INSERT INTO lessons VALUES (?,?)", ("after-update", json.dumps({"notes": "Manual edit after upgrade"})))
        Path(path).with_name("source.wav").write_bytes(b"synthetic source")
    elif operation == "read":
        data = db.execute("SELECT data FROM lessons WHERE id='after-update'").fetchone()
        assert json.loads(data[0]) == {"notes": "Manual edit after upgrade"}
        assert Path(path).with_name("source.wav").read_bytes() == b"synthetic source"
    elif operation == "schema":
        db.execute("PRAGMA user_version = 5")
    elif operation == "restore-test-schema":
        db.execute("PRAGMA user_version = 4")
'@ | Set-Content -LiteralPath $fixture -Encoding ascii

function Use-Fixture([string]$operation) {
    & $python $fixture $database $operation
    if ($LASTEXITCODE) { throw "Database fixture failed: $operation" }
}
Use-Fixture init
Copy-Item -LiteralPath $database -Destination $snapshot
$base = 'cceaa90b30fa48483e8890f4b21675d7a2337bc1'
$firstSource = 'a' * 40
$secondSource = 'b' * 40
$manifest = Join-Path $root 'manifest.json'
$signature = Join-Path $root 'manifest.sig'
$public = Join-Path $update 'trusted-public.xml'
$files = @(Get-ChildItem -LiteralPath $payload -File -Recurse | ForEach-Object {
    @{ path=$_.FullName.Substring($payload.Length+1).Replace('\','/'); bytes=$_.Length; sha256=(Get-FileHash -LiteralPath $_.FullName).Hash }
})
# `RSA::Create()` hands back an implementation whose `KeySize` cannot be assigned
# on this runtime ("'KeySize' is a ReadOnly property"), so the size is passed to
# the factory instead of set afterwards.
$rsa = [Security.Cryptography.RSA]::Create(3072)
$launch = Join-Path $releaseScripts 'launch-classroom.ps1'
$stage = Join-Path $releaseScripts 'stage-candidate.ps1'
$selection = Join-Path $update 'current.json'
$launcherArgs = @{UpdateRoot=$update; TrustedPublicKey=$public}

function Add-SignedSlot([string]$parent, [string]$source, [string]$version, [string]$contract) {
    $definition = [ordered]@{
        format=1; product='local.jim.aiclassroom'; platform='windows-x64'; version=$version
        base_sha=$parent; source_sha=$source; data_schema=4; data_contract=$contract; files=$files
    }
    [IO.File]::WriteAllText($manifest, ($definition | ConvertTo-Json -Depth 8))
    $signed = $rsa.SignData([IO.File]::ReadAllBytes($manifest), [Security.Cryptography.HashAlgorithmName]::SHA256, [Security.Cryptography.RSASignaturePadding]::Pkcs1)
    [IO.File]::WriteAllBytes($signature, $signed)
    & $stage -UpdateRoot $update -PayloadRoot $payload -Manifest $manifest -Signature $signature -TrustedPublicKey $public -ExpectedBaseSha $parent -DatabaseSnapshot $snapshot
}

function Assert-Active([string]$value) {
    if ((Get-Content -LiteralPath $selection -Raw | ConvertFrom-Json).active.id -cne $value) {
        throw 'The active slot did not match the expected program.'
    }
}

function Assert-Refused([scriptblock]$operation, [string]$message) {
    try { & $operation | Out-Null }
    catch { if ($_.Exception.Message -like "*$message*") { return }; throw }
    throw 'The update action was expected to be refused.'
}

function Test-ManagedWindow([string]$directory) {
    $webview = $env:WEBVIEW2_USER_DATA_FOLDER
    $app = $null
    try {
        $env:WEBVIEW2_USER_DATA_FOLDER = Join-Path $root 'webview'
        $launcherLog = Join-Path $root 'launcher-error.log'
        # `$entry` is the companion executable itself, so `Start-Process -PassThru`
        # never yields an `ExitCode` here (windows subsystem + Windows PowerShell
        # 5.1). `Process.Start` does, and the check below depends on it.
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $entry
        $psi.UseShellExecute = $false
        $psi.RedirectStandardError = $true
        $psi.CreateNoWindow = $true
        $launcher = [System.Diagnostics.Process]::Start($psi)
        $launcherStderr = $launcher.StandardError.ReadToEndAsync()
        $expected = Join-Path $directory 'payload/classroom-companion.exe'
        $ready = $false
        for ($attempt = 0; $attempt -lt 120 -and !$launcher.HasExited; $attempt++) {
            $app = Get-Process -Name classroom-companion -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $expected } | Select-Object -First 1
            if ($app -and $app.MainWindowHandle -ne 0) { $ready = $true; break }
            Start-Sleep -Milliseconds 250
        }
        if (!$ready) {
            $detail = Get-Content -LiteralPath $launcherLog -Raw -ErrorAction SilentlyContinue
            throw "The active program did not open its managed desktop window. $detail"
        }        $locked = $false
        try { [IO.File]::Open((Join-Path $update 'update.lock'), 'Open', 'ReadWrite', 'None').Dispose() }
        catch [IO.IOException] { $locked = $true }
        if (!$locked) { throw 'The launcher released the update lock while the window was open.' }
    } finally {
        $env:WEBVIEW2_USER_DATA_FOLDER = $webview
        if ($app -and !$app.HasExited) {
            [void]$app.CloseMainWindow()
            if (!$app.WaitForExit(10000)) { $app.Kill() }
        }
        if ($launcher -and !$launcher.WaitForExit(10000)) { $launcher.Kill() }
    }
    # Read the code through the parameterless overload, then compare. `ExitCode`
    # is only populated once the process object has actually reaped the child; a
    # bare `WaitForExit(ms)` leaves it empty, and empty compares unequal to 0 —
    # which reported a successful launch as a startup failure.
    if ($launcher) { $launcher.WaitForExit() }
    $launcherExit = if ($launcher) { $launcher.ExitCode } else { 0 }
    if ($launcherStderr) {
        $text = [string]$launcherStderr.Result
        if ($text) { [IO.File]::WriteAllText($launcherLog, $text) }
    }
    if ($launcher) { $launcher.Dispose() }
    if ($launcherExit -ne 0) {
        $detail = Get-Content -LiteralPath $launcherLog -Raw -ErrorAction SilentlyContinue
        throw "The launcher observed a desktop startup failure (exit $launcherExit). $detail"
    }
}

try {
    $rsa.ToXmlString($false) | Set-Content -LiteralPath $public
    $first = Add-SignedSlot $base $firstSource '1.1.0' 'classroom-v4'
    $second = Add-SignedSlot $firstSource $secondSource '2.0.0-rc.1' 'classroom-v4'
    $incompatible = Add-SignedSlot $firstSource ('c' * 40) '2.0.0-rc.2' 'incompatible-v4'
    & $launch @launcherArgs -Action Initialize -LibraryRoot $library -Candidate $first.Name -ExpectedBaseSha $base -LegacyExecutable $entry
    Assert-Active $first.Name
    Assert-Refused { & $launch @launcherArgs -Action Activate -Candidate $incompatible.Name } 'matching signed data contract'
    Use-Fixture enqueue
    Assert-Refused { & $launch @launcherArgs -Action Activate -Candidate $second.Name } 'unfinished jobs'
    Use-Fixture dequeue
    Assert-Active $first.Name
    & $launch @launcherArgs -Action Activate -Candidate $second.Name
    Assert-Active $second.Name
    [IO.File]::WriteAllText((Join-Path $update 'selection-interrupted.tmp'), '{"incomplete":')
    Test-ManagedWindow $second.FullName
    Test-ManagedWindow $second.FullName
    Use-Fixture write
    [IO.File]::AppendAllText((Join-Path $second.FullName 'payload/classroom-companion.exe'), 'damaged after activation')
    Use-Fixture schema
    Assert-Refused { & $launch @launcherArgs -Action Rollback } 'incompatible or has unfinished jobs'
    Assert-Active $second.Name
    Use-Fixture restore-test-schema
    $hash = (Get-FileHash -LiteralPath $database).Hash
    & $launch @launcherArgs -Action Rollback
    Assert-Active $first.Name
    if ((Get-FileHash -LiteralPath $database).Hash -ne $hash) { throw 'Rollback changed the live database.' }
    Use-Fixture read
    Use-Fixture schema
    Assert-Refused { & $launch @launcherArgs -Action Launch } 'incompatible or has unfinished jobs'
    Assert-Active $first.Name
    'PASS program activation, managed Windows startup, lock lifetime, contract mismatch, queue protection, damaged-slot recovery, manual data preservation and future schema refusal'
} finally { $rsa.Dispose() }
