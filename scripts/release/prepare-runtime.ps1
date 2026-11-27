[CmdletBinding()]
param(
    [string]$Archive = $env:CLASSROOM_PYTHON_ARCHIVE,
    [switch]$Offline
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$runtime = Join-Path $repo 'apps/desktop/src-tauri/runtime'
$required = @('python.exe', 'python312.dll', 'python312.zip', 'python312._pth')
if (@($required | Where-Object { -not (Test-Path -LiteralPath (Join-Path $runtime $_) -PathType Leaf) }).Count -eq 0) {
    return
}
if (!$Archive -and ($Offline -or $env:CARGO_NET_OFFLINE -eq 'true')) {
    throw 'Provide a local CPython archive with -Archive or CLASSROOM_PYTHON_ARCHIVE for an offline build.'
}
$url = 'https://www.python.org/ftp/python/3.12.10/python-3.12.10-embed-amd64.zip'
$downloaded = !$Archive
if ($Archive) {
    $archivePath = (Resolve-Path -LiteralPath $Archive).Path
} else {
    $archivePath = Join-Path ([IO.Path]::GetTempPath()) ("classroom-python-{0}.zip" -f [guid]::NewGuid())
}
try {
    if ($downloaded) { Invoke-WebRequest -UseBasicParsing $url -OutFile $archivePath }
    $hasher = [Security.Cryptography.SHA256]::Create()
    $stream = [IO.File]::OpenRead($archivePath)
    try {
        $digest = [BitConverter]::ToString($hasher.ComputeHash($stream)).Replace('-', '')
    } finally {
        $stream.Dispose()
        $hasher.Dispose()
    }
    if ($digest -ne '4ACBED6DD1C744B0376E3B1CF57CE906F9DC9E95E68824584C8099A63025A3C3') { throw 'Python runtime hash mismatch' }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $package = [IO.Compression.ZipFile]::OpenRead($archivePath)
    try {
        [IO.Directory]::CreateDirectory($runtime) | Out-Null
        foreach ($entry in $package.Entries) {
            if ($entry.Name -ne $entry.FullName) { throw "Unexpected runtime entry: $($entry.FullName)" }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $runtime $entry.Name), $true)
        }
    } finally {
        $package.Dispose()
    }
} finally {
    if ($downloaded -and (Test-Path -LiteralPath $archivePath)) { Remove-Item -LiteralPath $archivePath }
}
