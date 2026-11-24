$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$runtime = Join-Path $repo 'apps/desktop/src-tauri/runtime'
if ((Test-Path "$runtime/python.exe") -and (Test-Path "$runtime/python312.zip")) { return }
$url = 'https://www.python.org/ftp/python/3.12.10/python-3.12.10-embed-amd64.zip'
$archive = Join-Path ([IO.Path]::GetTempPath()) ("classroom-python-{0}.zip" -f [guid]::NewGuid())
try {
    Invoke-WebRequest -UseBasicParsing $url -OutFile $archive
    $hasher = [Security.Cryptography.SHA256]::Create()
    $stream = [IO.File]::OpenRead($archive)
    try {
        $digest = [BitConverter]::ToString($hasher.ComputeHash($stream)).Replace('-', '')
    } finally {
        $stream.Dispose()
        $hasher.Dispose()
    }
    if ($digest -ne '4ACBED6DD1C744B0376E3B1CF57CE906F9DC9E95E68824584C8099A63025A3C3') { throw 'Python runtime hash mismatch' }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $package = [IO.Compression.ZipFile]::OpenRead($archive)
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
    if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive }
}
