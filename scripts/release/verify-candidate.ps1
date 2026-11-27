[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$PayloadRoot,
    [Parameter(Mandatory)][string]$Manifest,
    [Parameter(Mandatory)][string]$Signature,
    [Parameter(Mandatory)][string]$TrustedPublicKey,
    [Parameter(Mandatory)][string]$ExpectedBaseSha
)

$ErrorActionPreference = 'Stop'

function Get-CandidateDigest([string]$path) {
    $stream = [IO.File]::Open($path, 'Open', 'Read', 'Read')
    try {
        $sha = [Security.Cryptography.SHA256]::Create()
        try { [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '') }
        finally { $sha.Dispose() }
    } finally { $stream.Dispose() }
}

$manifestFile = Get-Item -LiteralPath $Manifest
if ($manifestFile.PSIsContainer -or $manifestFile.Length -gt 4194304) {
    throw 'The candidate manifest exceeds the supported size.'
}
$manifestBytes = [IO.File]::ReadAllBytes($manifestFile.FullName)
$signatureFile = Get-Item -LiteralPath $Signature
if ($signatureFile.PSIsContainer -or $signatureFile.Length -gt 1024) {
    throw 'The candidate signature has an invalid size.'
}
$rsa = [Security.Cryptography.RSA]::Create()
try {
    $rsa.FromXmlString((Get-Content -LiteralPath $TrustedPublicKey -Raw))
    if ($rsa.KeySize -lt 3072 -or !$rsa.VerifyData(
            $manifestBytes, [IO.File]::ReadAllBytes($signatureFile.FullName),
            [Security.Cryptography.HashAlgorithmName]::SHA256,
            [Security.Cryptography.RSASignaturePadding]::Pkcs1)) {
        throw 'The candidate manifest signature is invalid.'
    }
} finally {
    $rsa.Dispose()
}

$document = [Text.UTF8Encoding]::new($false, $true).GetString($manifestBytes) | ConvertFrom-Json
if ($document.format -ne 1 -or $document.product -cne 'local.jim.aiclassroom' -or
    $document.platform -cne 'windows-x64' -or $document.version -notmatch '^\d+\.\d+\.\d+(?:-rc\.\d+)?$' -or
    $ExpectedBaseSha -notmatch '^[0-9a-f]{40}$' -or $document.base_sha -ine $ExpectedBaseSha -or
    $document.source_sha -notmatch '^[0-9a-f]{40}$' -or $document.data_schema -isnot [ValueType] -or
    $document.data_schema -lt 0 -or $document.data_schema -gt [uint32]::MaxValue -or $document.data_schema % 1 -ne 0 -or
    @($document.files).Count -eq 0 -or @($document.files).Count -gt 10000) {
    throw 'The manifest is incompatible with the expected base revision or package format.'
}

$root = Get-Item -LiteralPath $PayloadRoot
if (!$root.PSIsContainer -or ($root.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'The candidate payload must be a regular directory.'
}
$expected = [Collections.Generic.Dictionary[string,object]]::new([StringComparer]::OrdinalIgnoreCase)
foreach ($file in $document.files) {
    $relative = $file.path
    if ($relative -isnot [string] -or $relative -notmatch '^[A-Za-z0-9_-][A-Za-z0-9._/-]*$' -or
        $file.sha256 -notmatch '^[0-9a-f]{64}$' -or $file.bytes -isnot [ValueType] -or
        $file.bytes -lt 0 -or $file.bytes % 1 -ne 0) {
        throw 'The manifest contains an invalid file record.'
    }
    foreach ($part in $relative.Split('/')) {
        if (!$part -or $part[0] -eq '.' -or $part.EndsWith('.') -or
            $part -match '^(CON|PRN|AUX|NUL|COM[0-9]|LPT[0-9])(?:\.|$)') {
            throw 'The manifest contains an invalid Windows path.'
        }
    }
    if ($expected.ContainsKey($relative)) { throw 'The manifest contains a duplicate path.' }
    $expected.Add($relative, $file)
}
if (!$expected.ContainsKey('classroom-companion.exe')) {
    throw 'The candidate entry point is absent from the manifest.'
}

$directories = [Collections.Generic.Stack[object]]::new()
$directories.Push(@{path=$root.FullName; relative=''})
while ($directories.Count) {
    $directory = $directories.Pop()
    foreach ($entry in Get-ChildItem -LiteralPath $directory.path -Force) {
        $relative = $directory.relative + $entry.Name
        if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw 'The payload contains a symbolic link or junction.'
        }
        if ($entry.PSIsContainer) {
            $directories.Push(@{path=$entry.FullName; relative="$relative/"})
            continue
        }
        if (!$expected.ContainsKey($relative)) { throw "The payload contains an unlisted file: $relative" }
        $record = $expected[$relative]
        if ($entry.Length -ne $record.bytes -or
            (Get-CandidateDigest $entry.FullName) -ine $record.sha256) {
            throw "Candidate payload verification failed: $relative"
        }
        [void]$expected.Remove($relative)
    }
}
if ($expected.Count) { throw 'One or more candidate files are missing.' }

[pscustomobject]@{
    Version = $document.version
    SourceSha = $document.source_sha
    BaseSha = $document.base_sha
    DataSchema = $document.data_schema
    DataContract = $document.data_contract
}
