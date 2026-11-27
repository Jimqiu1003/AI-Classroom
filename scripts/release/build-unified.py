"""Build the full install-or-update package from Tauri's pinned NSIS template."""

import argparse
from pathlib import Path
import re
import shutil
import subprocess
import uuid


def replace_once(template, old, new):
    if template.count(old) != 1:
        raise ValueError(f"NSIS template changed near {old!r}")
    return template.replace(old, new, 1)


def build(template, makensis, output):
    source = template.read_text(encoding="utf-8-sig")
    if '!define INSTALLMODE "currentUser"' not in source or '!define ARCH "x64"' not in source:
        raise ValueError("Expected the Windows x64 per-user Tauri setup")
    macro = Path(__file__).with_name("unified-installer.nsh").resolve()
    source = replace_once(source, '\n${StrLoc}\n', f'\n${{StrLoc}}\n!include "{macro}"\n')
    original_init = '  ; Abort downgrades if they are disabled,'
    source = replace_once(source, original_init, "  !insertmacro ClassroomDetectInstall\n\n" + original_init)
    source = replace_once(
        source,
        '  StrCmp $4 "" +2 0\n    StrCpy $INSTDIR $4',
        '  ${If} $4 != ""\n  ${AndIf} ${FileExists} "$4\\${MAINBINARYNAME}.exe"'
        '\n    StrCpy $INSTDIR $4\n  ${EndIf}',
    )
    process_check = '!insertmacro CheckIfAppIsRunning "$INSTDIR\\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"'
    if source.count(process_check) != 2:
        raise ValueError("Expected process checks for install and uninstall")
    source = source.replace(process_check, '!insertmacro ClassroomRequireClosed "$INSTDIR\\${MAINBINARYNAME}.exe"')
    source = replace_once(source, '!define ALLOWDOWNGRADES "true"', '!define ALLOWDOWNGRADES "false"')
    matches = re.findall(r'^!define OUTFILE "([^"]+)"$', source, re.MULTILINE)
    if len(matches) != 1:
        raise ValueError("Installer output declaration changed")
    scratch = template.with_name(f"unified-{uuid.uuid4().hex}.nsi")
    built = template.with_name(scratch.stem + ".exe")
    if output.exists():
        raise FileExistsError(output)
    source = replace_once(source, f'!define OUTFILE "{matches[0]}"', f'!define OUTFILE "{built}"')
    try:
        scratch.write_text(source, encoding="utf-8-sig")
        subprocess.run([str(makensis), "/NOCD", "/V2", str(scratch)], cwd=template.parent, check=True)
        output.parent.mkdir(parents=True, exist_ok=True)
        with built.open("rb") as installer, output.open("xb") as destination:
            shutil.copyfileobj(installer, destination)
    finally:
        scratch.unlink(missing_ok=True)
        built.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--template", type=Path, required=True)
    parser.add_argument("--makensis", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    build(args.template.resolve(), args.makensis.resolve(), args.output.resolve())


if __name__ == "__main__":
    main()
