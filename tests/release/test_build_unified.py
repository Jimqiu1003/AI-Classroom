"""build-unified.py 的回归测试。

安装界面靠替换 Tauri 生成的 NSIS 模板文本实现。这种做法的风险只有一个：模板
变了，替换点悄悄不命中，产出一个界面残缺的安装包。这些用例把每条锚点钉住。

跑法（无需 pytest）：python -m unittest discover -s tests/release -p "test_*.py"
"""

import re
import unittest
from pathlib import Path
import sys

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts" / "release"))

import importlib.util

spec = importlib.util.spec_from_file_location(
    "build_unified", REPO / "scripts" / "release" / "build-unified.py"
)
build_unified = importlib.util.module_from_spec(spec)
spec.loader.exec_module(build_unified)

TEMPLATE = REPO / "apps/desktop/src-tauri/target/release/nsis/x64/installer.nsi"
MACRO = REPO / "scripts/release/unified-installer.nsh"
LANGUAGE = REPO / "scripts/release/installer-zh.nsh"
TAURI_LANGUAGE = TEMPLATE.with_name("English.nsh")


def transform(source, outfile="C:/build/AI-Classroom-Setup-x64.exe"):
    return build_unified.transform(source, MACRO, LANGUAGE, outfile)


def template_text():
    return TEMPLATE.read_text(encoding="utf-8-sig")


@unittest.skipUnless(TEMPLATE.exists(), "Tauri 尚未生成 NSIS 模板")
class TransformTests(unittest.TestCase):
    def setUp(self):
        self.output = transform(template_text())

    def test_four_pages_in_order(self):
        positions = [self.output.index(page) for page in build_unified.PAGE_ORDER]
        self.assertEqual(positions, sorted(positions))
        for page in build_unified.PAGE_ORDER:
            self.assertEqual(self.output.count(page), 1, page)

    def test_no_stock_page_left(self):
        for fragment in build_unified.FORBIDDEN:
            self.assertNotIn(fragment, self.output)

    def test_interface_macros_are_included_once(self):
        self.assertEqual(self.output.count('!include "{}"'.format(MACRO.resolve())), 1)

    def test_include_precedes_page_declarations(self):
        self.assertLess(
            self.output.index("unified-installer.nsh"),
            self.output.index("Page custom ClassroomPageWelcome"),
        )

    def test_both_process_checks_replaced(self):
        needle = '!insertmacro ClassroomRequireClosed "$INSTDIR\\${MAINBINARYNAME}.exe"'
        self.assertEqual(self.output.count(needle), 2)
        self.assertNotIn("!insertmacro CheckIfAppIsRunning", self.output)

    def test_every_page_function_exists(self):
        macro = MACRO.read_text(encoding="utf-8")
        for name in (
            "ClassroomPageWelcome",
            "ClassroomPageOptions",
            "ClassroomPageOptionsLeave",
            "ClassroomPageFinish",
            "ClassroomPageFinishLeave",
            "ClassroomPrepareFonts",
        ):
            self.assertIn("Function {}".format(name), macro, name)

    def test_every_inserted_macro_is_defined(self):
        macro = MACRO.read_text(encoding="utf-8")
        inserted = set(re.findall(r"!insertmacro (Classroom\w+)", self.output))
        self.assertTrue(inserted, "没有插入任何界面宏")
        for name in inserted:
            self.assertRegex(macro, r"!macro {}\b".format(name), name)

    def test_language_is_simplified_chinese_only(self):
        self.assertEqual(self.output.count('!insertmacro MUI_LANGUAGE "SimpChinese"'), 1)
        self.assertIn('!include "{}"'.format(LANGUAGE.resolve()), self.output)
        self.assertNotIn("English.nsh", self.output)

    def test_output_file_name_is_rewritten(self):
        self.assertIn('!define OUTFILE "', self.output)
        self.assertIn("AI-Classroom-Setup-x64.exe", self.output)
        self.assertNotIn('!define OUTFILE "nsis-output.exe"', self.output)

    def test_downgrades_stay_disabled(self):
        self.assertIn('!define ALLOWDOWNGRADES "false"', self.output)

    def test_transform_is_deterministic(self):
        self.assertEqual(self.output, transform(template_text()))


@unittest.skipUnless(TEMPLATE.exists(), "Tauri 尚未生成 NSIS 模板")
class DriftTests(unittest.TestCase):
    """删掉任意一个锚点都必须立刻失败，并且报出是哪一个。"""

    ANCHORS = {
        "page_welcome": "; 1. Welcome Page",
        "page_reinstall": "Page custom PageReinstall PageLeaveReinstall",
        "page_directory": "!insertmacro MUI_PAGE_DIRECTORY",
        "page_finish": "!insertmacro MUI_PAGE_FINISH",
        "mui_language": '!insertmacro MUI_LANGUAGE "English"',
        "allow_downgrades": '!define ALLOWDOWNGRADES "true"',
    }

    def test_each_anchor_is_required(self):
        for label, fragment in self.ANCHORS.items():
            with self.subTest(anchor=label):
                broken = template_text().replace(fragment, "; removed by a future Tauri")
                with self.assertRaises(build_unified.TemplateDrift) as caught:
                    transform(broken)
                self.assertIn(label, str(caught.exception))

    def test_missing_current_user_mode_is_rejected(self):
        broken = template_text().replace('!define INSTALLMODE "currentUser"', '!define INSTALLMODE "both"')
        with self.assertRaises(build_unified.TemplateDrift):
            transform(broken)

    def test_duplicate_anchor_is_rejected(self):
        doubled = template_text().replace(
            "!insertmacro MUI_PAGE_WELCOME", "!insertmacro MUI_PAGE_WELCOME\n!insertmacro MUI_PAGE_WELCOME"
        )
        with self.assertRaises(build_unified.TemplateDrift):
            transform(doubled)


class ValidateTests(unittest.TestCase):
    def test_rejects_wrong_page_order(self):
        text = "\n".join(reversed(build_unified.PAGE_ORDER))
        text += "\n!insertmacro ClassroomRequireClosed \"$INSTDIR\\${MAINBINARYNAME}.exe\"\n" * 2
        with self.assertRaises(build_unified.TemplateDrift):
            build_unified.validate(text)

    def test_rejects_missing_process_guard(self):
        text = "\n".join(build_unified.PAGE_ORDER)
        with self.assertRaises(build_unified.TemplateDrift):
            build_unified.validate(text)


@unittest.skipUnless(TAURI_LANGUAGE.exists(), "Tauri 尚未生成语言文件")
class LanguageParityTests(unittest.TestCase):
    """我们自己写的中文语言文件必须覆盖 Tauri 模板引用的每一个字符串 id。

    漏一个，运行时界面上就会直接打出 id 名字。
    """

    def test_ids_cover_the_generated_language_file(self):
        def ids(path):
            return set(re.findall(r"^LangString (\S+) ", path.read_text(encoding="utf-8-sig"), re.MULTILINE))

        expected = ids(TAURI_LANGUAGE)
        actual = ids(LANGUAGE)
        self.assertEqual(expected - actual, set(), "中文语言文件缺少这些 id")

    def test_chinese_file_targets_the_simplified_chinese_language(self):
        text = LANGUAGE.read_text(encoding="utf-8")
        self.assertIn("${LANG_SIMPCHINESE}", text)
        self.assertNotIn("${LANG_ENGLISH}", text)


if __name__ == "__main__":
    unittest.main()
