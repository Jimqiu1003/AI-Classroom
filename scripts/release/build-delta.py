"""Build an offline file-level NSIS update from verified previous full packages."""
import argparse
import hashlib
import re
import subprocess
import tempfile
from pathlib import Path

DEFINE = re.compile(r'^!define (\w+) "([^"]*)"$', re.MULTILINE)
RESOURCE = re.compile(r'^\s*File /a "/oname=([^"]+)" "([^"]+)"$', re.MULTILINE)
VERSION = re.compile(r"_(\d+\.\d+\.\d+(?:-rc\.\d+)?)_x64-setup\.exe$", re.IGNORECASE)
MAIN_FILE = '  File "${MAINBINARYSRCPATH}"'
INIT = "  !insertmacro SetContext\n\n  ${If} $INSTDIR"
BASE_GUARD = r'''
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File /oname=verify-update.ps1 "__GUARD_FILE__"
  nsExec::ExecToStack '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\verify-update.ps1" -Root "$INSTDIR" -InstalledVersion "$R0"'
  Pop $0
  Pop $1
  ${If} $0 != "0"
    MessageBox MB_ICONSTOP|MB_OK "$1$\r$\nUse the full setup with /UPDATE /P if your version or files do not match." /SD IDOK
    SetErrorLevel 2
    Quit
  ${EndIf}
  SetOutPath "$INSTDIR"
'''


def version_key(version):
    numbers, _, rc = version.partition("-rc.")
    return (*map(int, numbers.split(".")), not rc, int(rc or 0))


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def replace_once(text, old, new):
    if text.count(old) != 1:
        raise ValueError(f"Tauri NSIS template changed near {old!r}; rebuild the full installer")
    return text.replace(old, new, 1)


def build_delta(template, target, baselines, seven_zip, makensis, output, scratch):
    source = template.read_text(encoding="utf-8-sig")
    defines = dict(DEFINE.findall(source))
    target_version = defines["VERSION"]
    executable = defines["MAINBINARYNAME"] + ".exe"
    resources = RESOURCE.findall(source)
    if not resources or defines["INSTALLMODE"] != "currentUser" or defines["ARCH"] != "x64":
        raise ValueError("Expected the generated Windows x64 per-user NSIS template")

    target_match = VERSION.search(target.name)
    if not target_match or target_match[1] != target_version:
        raise ValueError("Target full installer version must match the generated template")
    current = scratch / "current"
    subprocess.run([str(seven_zip), "x", "-y", f"-o{current}", str(target)],
                   check=True, stdout=subprocess.DEVNULL)
    current_exe = current / executable
    if not current_exe.is_file():
        raise ValueError("Target installer is missing the main executable")
    source = replace_once(source, f'!define MAINBINARYSRCPATH "{defines["MAINBINARYSRCPATH"]}"',
                          f'!define MAINBINARYSRCPATH "{current_exe}"')

    old_versions = {}
    for baseline in baselines:
        match = VERSION.search(baseline.name)
        if not match or version_key(match[1]) >= version_key(target_version):
            raise ValueError(f"Invalid previous installer version: {baseline.name}")
        old_version = match[1]
        if old_version in old_versions:
            raise ValueError(f"Duplicate baseline version: {old_version}")
        extracted = scratch / old_version
        subprocess.run([str(seven_zip), "x", "-y", f"-o{extracted}", str(baseline)],
                       check=True, stdout=subprocess.DEVNULL)
        old_versions[old_version] = extracted

    skipped = {}
    for match in RESOURCE.finditer(source):
        rel = match[1]
        if not re.fullmatch(r"[\w.\\-]+", rel, re.ASCII) or ".." in Path(rel).parts:
            raise ValueError(f"Unexpected installed resource path: {rel}")
        checksum = sha(current / rel)
        if all((old/rel).is_file() and sha(old/rel) == checksum for old in old_versions.values()):
            skipped[rel] = checksum
    if not skipped:
        raise ValueError("No unchanged components for these baselines; distribute full setup")
    source = RESOURCE.sub(
        lambda m: "" if m[1] in skipped else m[0].replace(m[2], str(current/m[1])),
        source,
    )

    guard = scratch / "verify-update.ps1"
    versions = "\n".join(f"  '{version}' = '{sha(old/executable)}'" for version, old in old_versions.items())
    digests = "\n".join(f"  '{rel}' = '{checksum}'" for rel, checksum in skipped.items())
    guard.write_text(f"""param([string]$Root,[string]$InstalledVersion)
$ErrorActionPreference = 'Stop'
$versions = @{{
{versions}
}}
$expected = @{{
{digests}
}}
if ([string]::IsNullOrEmpty($InstalledVersion) -or !$versions.ContainsKey($InstalledVersion)) {{
    Write-Output "Unsupported installed version: $InstalledVersion"
    exit 2
}}
$exe = Join-Path $Root '{executable}'
$running = Get-Process -Name '{defines["MAINBINARYNAME"]}' -ErrorAction SilentlyContinue |
    Where-Object {{ $_.Path -eq $exe }}
if ($running) {{
    Write-Output "Close AI Classroom Companion after saving your work, then retry."
    exit 2
}}
$expected['{executable}'] = $versions[$InstalledVersion]
$sha = [Security.Cryptography.SHA256]::Create()
foreach ($file in $expected.Keys) {{
    $path = Join-Path $Root $file
    if (![IO.File]::Exists($path)) {{
        Write-Output "Installed file is missing: $file"
        exit 2
    }}
    $inputFile = [IO.File]::OpenRead($path)
    try {{
        $hash = [BitConverter]::ToString($sha.ComputeHash($inputFile)).Replace('-', '')
    }} finally {{
        $inputFile.Dispose()
    }}
    if ($hash -ne $expected[$file]) {{
        Write-Output "Installed file does not match: $file"
        exit 2
    }}
}}
$sha.Dispose()
exit 0
""", encoding="ascii")

    source = replace_once(source, INIT, "  StrCpy $PassiveMode 1\n  StrCpy $UpdateMode 1\n" + INIT)
    source = replace_once(source, 'Section Install\n  SetOutPath $INSTDIR\n',
                          'Section Install\n  SetOutPath $INSTDIR\n'
                          '  ReadRegStr $R0 SHCTX "${UNINSTKEY}" "DisplayVersion"\n'
                          + BASE_GUARD.replace("__GUARD_FILE__", str(guard)))
    source = replace_once(source, f'!define OUTFILE "{defines["OUTFILE"]}"', f'!define OUTFILE "{output}"')
    delta_template = scratch / "delta.nsi"
    delta_template.write_text(source, encoding="utf-8-sig")
    subprocess.run([str(makensis), "/NOCD", "/V2", str(delta_template)],
                   cwd=template.parent, check=True)
    print(f"{output.name}: {output.stat().st_size:,} bytes; "
          f"{len(skipped)} unchanged files reused; bases: {', '.join(old_versions)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--template", type=Path, required=True)
    parser.add_argument("--target", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, action="append", required=True)
    parser.add_argument("--seven-zip", type=Path, required=True)
    parser.add_argument("--makensis", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    output = args.output.resolve()
    if output.exists():
        parser.error("Choose a new output filename to keep previous release artifacts")
    with tempfile.TemporaryDirectory(prefix="classroom-delta-") as tmp:
        build_delta(args.template.resolve(), args.target.resolve(), [p.resolve() for p in args.baseline],
                    args.seven_zip.resolve(), args.makensis.resolve(), output, Path(tmp))


if __name__ == "__main__":
    main()
