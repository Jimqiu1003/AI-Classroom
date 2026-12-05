import os
from pathlib import Path
import re
import unittest


class PortableReleasePaths(unittest.TestCase):
    def test_shipped_scripts_have_no_fixed_filesystem_roots(self):
        repo = Path(__file__).resolve().parents[2]
        fixed_path = re.compile(r"(?<![\w%])(?:[A-Za-z]:[\\]|[A-Za-z]:/(?!/)|/(?:Users|home)/[^/\s]+)")
        source_dirs = (
            "scripts/release", "scripts/dev", "workers/ai", "apps/desktop/src",
            "apps/desktop/src-tauri/src/models", ".github/workflows",
        )
        suffixes = {".ps1", ".py", ".nsh", ".ts", ".tsx", ".rs", ".json", ".yml", ".yaml"}
        files = [repo / "apps/desktop/src-tauri/tauri.conf.json"]
        files.extend(file for folder in source_dirs for file in (repo / folder).rglob("*")
                     if file.suffix in suffixes)
        for file in files:
            with self.subTest(path=file.relative_to(repo)):
                self.assertFalse(fixed_path.search(file.read_text(encoding="utf-8-sig")),
                                 "源码包含固定的本地文件路径")

    def test_release_binary_has_no_build_machine_paths(self):
        repo = Path(__file__).resolve().parents[2]
        executable = repo / "apps/desktop/src-tauri/target/release/classroom-companion.exe"
        if not executable.is_file():
            self.skipTest("需要正式发布构建产物")
        binary = executable.read_bytes().lower()
        paths = [repo, Path.home()]
        paths.extend(Path(value).resolve() for key in ("CARGO_HOME", "RUSTUP_HOME")
                     if (value := os.environ.get(key)))
        for path in paths:
            if path == Path(path.anchor):
                continue
            with self.subTest(path_kind="workspace" if path == repo else "build environment"):
                for spelling in {str(path), path.as_posix()}:
                    for encoding in ("utf-8", "utf-16-le"):
                        needle = spelling.encode(encoding).lower()
                        self.assertFalse(needle in binary, "发布程序包含构建机目录")
