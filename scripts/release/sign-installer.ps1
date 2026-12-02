[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$File,
    [string]$Certificate = $env:CLASSROOM_SIGN_PFX,
    [string]$Password = $env:CLASSROOM_SIGN_PASSWORD,
    [string]$Timestamp = 'http://timestamp.digicert.com'
)

# 给 EXE 做 Authenticode 签名；没有证书就返回 "unsigned"，绝不自签一份冒充正式签名。
#
# 证书来源（按顺序）：
#   1. -Certificate / CLASSROOM_SIGN_PFX：PFX 文件路径，配 CLASSROOM_SIGN_PASSWORD；
#   2. 证书已在当前用户/机器证书存储里时，CLASSROOM_SIGN_THUMBPRINT 指定 SHA-1 指纹。
# CI 上用 GitHub Actions Secrets 注入，见 .github/workflows/windows.yml。

$ErrorActionPreference = 'Stop'
$target = (Resolve-Path -LiteralPath $File).Path

function Find-SignTool {
    $roots = @(
        (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10/bin'),
        (Join-Path $env:ProgramFiles 'Windows Kits/10/bin')
    ) | Where-Object { $_ -and (Test-Path -LiteralPath $_) }
    foreach ($root in $roots) {
        $candidate = Get-ChildItem -LiteralPath $root -Directory |
            Sort-Object Name -Descending |
            ForEach-Object { Join-Path $_.FullName 'x64/signtool.exe' } |
            Where-Object { Test-Path -LiteralPath $_ } |
            Select-Object -First 1
        if ($candidate) { return $candidate }
    }
    $onPath = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($onPath) { return $onPath.Source }
    return $null
}

if (!$Certificate -and !$env:CLASSROOM_SIGN_THUMBPRINT) {
    Write-Warning "未配置代码签名证书：$([IO.Path]::GetFileName($target)) 保持未签名状态。"
    Write-Output 'unsigned'
    return
}

$signtool = Find-SignTool
if (!$signtool) {
    throw 'No signtool.exe found. Install the Windows SDK signing tools to sign releases.'
}

$arguments = @('sign', '/fd', 'SHA256', '/tr', $Timestamp, '/td', 'SHA256')
if ($Certificate) {
    if (!(Test-Path -LiteralPath $Certificate)) { throw "Signing certificate not found: $Certificate" }
    $arguments += @('/f', (Resolve-Path -LiteralPath $Certificate).Path)
    if ($Password) { $arguments += @('/p', $Password) }
} else {
    $arguments += @('/sha1', $env:CLASSROOM_SIGN_THUMBPRINT)
}
$arguments += $target

& $signtool @arguments
if ($LASTEXITCODE -ne 0) { throw "signtool failed with status $LASTEXITCODE." }
& $signtool verify /pa $target
if ($LASTEXITCODE -ne 0) { throw 'Signature verification failed after signing.' }

$signature = Get-AuthenticodeSignature -LiteralPath $target
Write-Output ("signed:{0}:{1}" -f $signature.SignerCertificate.Subject, $signature.SignerCertificate.Thumbprint)
