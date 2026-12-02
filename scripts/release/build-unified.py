"""Build the Windows setup program from Tauri's generated NSIS template.

Tauri 生成 `installer.nsi` 之后，安装界面与安装前检查还没写进去。这个脚本按
固定锚点把 `unified-installer.nsh`（界面、预检、快捷方式）和语言文件注入，然后
调用 makensis 产出 setup.exe。

注入方式是文本替换，所以每个锚点都必须「恰好命中一次」：Tauri 升级模板时锚点
一旦漂移，这里立即失败并指出是哪个替换点，而不是悄悄产出一个界面残缺的安装包。
`tests/release/test_build_unified.py` 对同一批锚点做回归。
"""

import argparse
from pathlib import Path
import re
import subprocess
import uuid

# 模板里必须存在的两行：一旦 Tauri 换了安装模式或架构，默认路径契约就变了，
# 后续所有假设都不再成立。
REQUIRED_DEFINES = ('!define INSTALLMODE "currentUser"', '!define ARCH "x64"')

# 四个向导页面必须按这个顺序出现。安装进度页用 MUI 自带的 INSTFILES，
# 它给的是真实进度与真实日志，不是定时器。
PAGE_ORDER = [
    "Page custom ClassroomPageWelcome",
    "Page custom ClassroomPageOptions ClassroomPageOptionsLeave",
    "!insertmacro MUI_PAGE_INSTFILES",
    "Page custom ClassroomPageFinish ClassroomPageFinishLeave",
]

# 改造后不该再出现的模板片段。留下任何一个都说明有替换点没命中。
FORBIDDEN = [
    "!insertmacro MUI_PAGE_WELCOME",
    "!insertmacro MUI_PAGE_DIRECTORY",
    "!insertmacro MUI_PAGE_FINISH",
    "Page custom PageReinstall PageLeaveReinstall",
    '!insertmacro MUI_LANGUAGE "English"',
]


class TemplateDrift(ValueError):
    """生成的 NSIS 模板与预期的锚点不再一致。"""


def replace_once(source, old, new, label):
    count = source.count(old)
    if count != 1:
        raise TemplateDrift(
            f"替换点 {label!r} 命中 {count} 次（应为 1 次）；"
            "Tauri 生成的 NSIS 模板已改变，请先核对 installers 页面结构。"
        )
    return source.replace(old, new, 1)


def transform(source, macro, language, outfile):
    """把界面与语言注入模板，返回新的脚本文本。纯函数，便于测试。"""
    for define in REQUIRED_DEFINES:
        if define not in source:
            raise TemplateDrift(f"模板缺少 {define!r}，已不是当前用户安装的 x64 包")

    # 1. 注入界面与预检宏。必须落在 InstallDir 之后：此时 PRODUCTNAME /
    #    VERSION / UNINSTKEY 等 define 都已存在，Function 体里的 ${...}
    #    才会在解析期展开（宏体可以晚展开，Function 体不行）。
    source = replace_once(
        source,
        'InstallDir "${PLACEHOLDER_INSTALL_DIR}"',
        'InstallDir "${PLACEHOLDER_INSTALL_DIR}"\n\n!include "' + str(macro) + '"',
        "install_dir_include",
    )

    # 2. .onInit 里，默认安装位置算完、语言选完、多用户上下文就绪之后检查环境。
    source = replace_once(
        source,
        "  ; Abort downgrades if they are disabled,",
        "  !insertmacro ClassroomCheckHost\n"
        "  !insertmacro ClassroomDetectInstall\n"
        "  !insertmacro ClassroomCheckUpdaterLock\n\n"
        "  ; Abort downgrades if they are disabled,",
        "oninit_checks",
    )

    # 3. RestorePreviousInstallLocation 只判断 $4 非空就把它当目录用，而 Tauri
    #    自己写进去的是带引号的字符串。补一个 exe 存在性判断，避免把舞台设到
    #    一个不存在的路径上。
    source = replace_once(
        source,
        '  StrCmp $4 "" +2 0\n    StrCpy $INSTDIR $4',
        '  ${If} $4 != ""\n  ${AndIf} ${FileExists} "$4\\${MAINBINARYNAME}.exe"\n'
        "    StrCpy $INSTDIR $4\n  ${EndIf}",
        "restore_previous_install_location",
    )

    # 4. 进程检查换成能看见 Worker 与更新器槽位的版本（模板里有两处：安装、卸载）。
    process_check = (
        '!insertmacro CheckIfAppIsRunning "$INSTDIR\\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"'
    )
    if source.count(process_check) != 2:
        raise TemplateDrift(
            f"替换点 'process_checks' 命中 {source.count(process_check)} 次（应为 2 次）"
        )
    source = source.replace(
        process_check, '!insertmacro ClassroomRequireClosed "$INSTDIR\\${MAINBINARYNAME}.exe"'
    )

    # 5. 禁止降级。Tauri 默认允许，会在旧版覆盖新版后把已迁移的数据库留在
    #    旧 schema 上。
    source = replace_once(
        source,
        '!define ALLOWDOWNGRADES "true"',
        '!define ALLOWDOWNGRADES "false"',
        "allow_downgrades",
    )

    # 6. 页面：欢迎页
    source = replace_once(
        source,
        "; 1. Welcome Page\n"
        "!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive\n"
        "!insertmacro MUI_PAGE_WELCOME",
        "; 1. 欢迎页（自定义：品牌、版本、安装范围）\n"
        "Page custom ClassroomPageWelcome",
        "page_welcome",
    )

    # 7. 页面：维护选项页（添加/卸载旧版本）不再出现在向导里。升级、修复、
    #    降级判断在 .onInit 的 ClassroomDetectInstall 中完成，用户看到的只是
    #    「升级」而不是一组需要自己选的维护选项。
    source = replace_once(
        source,
        "; 4. Custom page to ask user if he wants to reinstall/uninstall\n"
        ";    only if a previous installation was detected\n"
        "Var ReinstallPageCheck\n"
        "Page custom PageReinstall PageLeaveReinstall",
        "; 4. 维护选项页已并入 .onInit 的版本判断，向导不再单独展示",
        "page_reinstall",
    )
    # 页面去掉之后，PageReinstall / PageLeavesReinstall 成了无引用函数，链接器
    # 会把它们清零并各报一条 6010。留着只会训练人忽略警告，整块删掉。
    # FindWixInstall 在此之前，.onInit 的降级判断仍然要用它。
    source, removed = re.subn(
        r"^Function PageReinstall\b.*?(?=^; 5\. )",
        "",
        source,
        count=1,
        flags=re.MULTILINE | re.DOTALL,
    )
    if removed != 1:
        raise TemplateDrift("删不掉维护选项页的函数块：模板结构与预期不符")
    source, removed = re.subn(
        r"^Function SkipIfPassive\n(?:.*\n)*?FunctionEnd\n",
        "",
        source,
        count=1,
        flags=re.MULTILINE,
    )
    if removed != 1:
        raise TemplateDrift("删不掉 SkipIfPassive：模板结构与预期不符")

    # 8. 页面：安装位置页 + 开始菜单页合并成「安装选项」页
    source = replace_once(
        source,
        "; 5. Choose install directory page\n"
        "!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive\n"
        "!insertmacro MUI_PAGE_DIRECTORY",
        "; 5. 安装选项页（位置 + 快捷方式），替代 MUI 的目录页\n"
        "Page custom ClassroomPageOptions ClassroomPageOptionsLeave",
        "page_directory",
    )

    # 9. 页面：安装进度页保留 MUI 自带实现，只补标题与进度条样式。
    source = replace_once(
        source,
        "; 7. Installation page\n!insertmacro MUI_PAGE_INSTFILES",
        "; 7. 安装进度页：MUI 自带，进度与日志都是真实的\n"
        '!define MUI_INSTFILESPAGE_PROGRESSBAR "smooth"\n'
        '!define MUI_PAGE_HEADER_TEXT "正在安装 AI Classroom"\n'
        '!define MUI_PAGE_HEADER_SUBTEXT "正在部署程序文件与内置 Python 运行时。"\n'
        "!insertmacro MUI_PAGE_INSTFILES",
        "page_instfiles",
    )

    # 10. 页面：完成页换成自定义页（版本号、启动选项、明确的完成按钮）
    source = replace_once(
        source,
        "; 8. Finish page\n"
        ";\n"
        "; Don't auto jump to finish page after installation page,\n"
        "; because the installation page has useful info that can be used debug any issues with the installer.\n"
        "!define MUI_FINISHPAGE_NOAUTOCLOSE\n"
        "; Use show readme button in the finish page as a button create a desktop shortcut\n"
        "!define MUI_FINISHPAGE_SHOWREADME\n"
        '!define MUI_FINISHPAGE_SHOWREADME_TEXT "$(createDesktop)"\n'
        "!define MUI_FINISHPAGE_SHOWREADME_FUNCTION CreateOrUpdateDesktopShortcut\n"
        "; Show run app after installation.\n"
        "!define MUI_FINISHPAGE_RUN\n"
        "!define MUI_FINISHPAGE_RUN_FUNCTION RunMainBinary\n"
        "!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive\n"
        "!insertmacro MUI_PAGE_FINISH",
        "; 8. 完成页（自定义：版本号 + 立即启动）\n"
        "Page custom ClassroomPageFinish ClassroomPageFinishLeave",
        "page_finish",
    )

    # 11. 快捷方式按选项页的两个勾选框分别创建。
    source = replace_once(
        source,
        "  ; Create start menu shortcut\n"
        "  !insertmacro MUI_STARTMENU_WRITE_BEGIN Application\n"
        "    Call CreateOrUpdateStartMenuShortcut\n"
        "  !insertmacro MUI_STARTMENU_WRITE_END",
        "  ; Create start menu shortcut\n"
        "  !insertmacro MUI_STARTMENU_WRITE_BEGIN Application\n"
        "    !insertmacro ClassroomCreateStartMenuShortcut\n"
        "  !insertmacro MUI_STARTMENU_WRITE_END",
        "shortcut_start_menu",
    )
    source = replace_once(
        source,
        "  ; Create desktop shortcut for silent and passive installers\n"
        "  ; because finish page will be skipped\n"
        "  ${If} $PassiveMode = 1\n"
        "  ${OrIf} ${Silent}\n"
        "    Call CreateOrUpdateDesktopShortcut\n"
        "  ${EndIf}",
        "  ; 桌面快捷方式：交互式安装由选项页决定，静默安装沿用默认勾选\n"
        "  !insertmacro ClassroomCreateDesktopShortcut",
        "shortcut_desktop",
    )

    # 12. 安装程序自己的图标：默认是 NSIS 的老图标，和产品毫无关系。
    icon = Path(__file__).resolve().parents[2] / "apps/desktop/src-tauri/icons/icon.ico"
    if icon.exists():
        source = replace_once(
            source,
            '!define INSTALLERICON ""',
            '!define INSTALLERICON "{}"'.format(icon),
            "installer_icon",
        )
        source = replace_once(
            source,
            '!define UNINSTALLERICON ""',
            '!define UNINSTALLERICON "{}"'.format(icon),
            "uninstaller_icon",
        )

    # 13. 语言：Tauri 只生成英文包，装出来的向导是中英混排。换成简体中文。
    source = replace_once(
        source,
        '!insertmacro MUI_LANGUAGE "English"',
        '!insertmacro MUI_LANGUAGE "SimpChinese"',
        "mui_language",
    )
    english = re.findall(r'^[ \t]*!include "([^"]*English\.nsh)"$', source, re.MULTILINE)
    if len(english) != 1:
        raise TemplateDrift(
            f"替换点 'language_file' 命中 {len(english)} 次（应为 1 次）；"
            "Tauri 的语言文件引用方式已改变。"
        )
    source = replace_once(
        source, f'!include "{english[0]}"', f'!include "{language}"', "language_file"
    )
    # `LangString x 0` 里的 0 指的是「上一个插入的语言」，只对 MUI 生成的语言
    # 生效；换成 SimpChinese 之后 makensis 会警告这个 id 没有字符串。
    source = replace_once(
        source,
        'LangString choowHowToInstall 0 ""',
        'LangString choowHowToInstall ${LANG_SIMPCHINESE} ""',
        "language_fallback",
    )

    # 13. 输出文件名
    matches = re.findall(r'^!define OUTFILE "([^"]+)"$', source, re.MULTILINE)
    if len(matches) != 1:
        raise TemplateDrift("安装包的 OUTFILE 声明数量异常")
    source = replace_once(
        source,
        f'!define OUTFILE "{matches[0]}"',
        f'!define OUTFILE "{outfile}"',
        "outfile",
    )

    validate(source)
    return source


def validate(source):
    """确认改造结果自身是完整的，而不仅是每个替换点都命中过。"""
    positions = []
    for page in PAGE_ORDER:
        if source.count(page) != 1:
            raise TemplateDrift(f"页面声明 {page!r} 出现 {source.count(page)} 次（应为 1 次）")
        positions.append(source.index(page))
    if positions != sorted(positions):
        raise TemplateDrift("四个向导页面的顺序不是 欢迎 → 选项 → 进度 → 完成")
    for fragment in FORBIDDEN:
        if fragment in source:
            raise TemplateDrift(f"改造后仍残留模板片段：{fragment!r}")
    if source.count('!insertmacro ClassroomRequireClosed "$INSTDIR\\${MAINBINARYNAME}.exe"') != 2:
        raise TemplateDrift("安装与卸载都必须做进程占用检查")


def build(template, makensis, output):
    if output.exists():
        raise FileExistsError(output)
    output.parent.mkdir(parents=True, exist_ok=True)
    source = transform(
        template.read_text(encoding="utf-8-sig"),
        Path(macro_path()).resolve(),
        Path(language_path()).resolve(),
        output.resolve(),
    )
    scratch = template.with_name(f"unified-{uuid.uuid4().hex}.nsi")
    try:
        scratch.write_text(source, encoding="utf-8-sig")
        subprocess.run([str(makensis), "/NOCD", "/V2", str(scratch)], cwd=template.parent, check=True)
    finally:
        scratch.unlink(missing_ok=True)


def macro_path():
    return Path(__file__).with_name("unified-installer.nsh")


def language_path():
    return Path(__file__).with_name("installer-zh.nsh")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--template", type=Path, required=True)
    parser.add_argument("--makensis", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    build(args.template.resolve(), args.makensis.resolve(), args.output.resolve())


if __name__ == "__main__":
    main()
