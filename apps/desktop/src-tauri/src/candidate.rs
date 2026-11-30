use super::{err, Result};
use rusqlite::{
    backup::{Backup, StepResult},
    Connection, OpenFlags,
};
use std::{env, os::windows::process::CommandExt, path::Path, process::Command};

pub(super) fn launch_registered_install() -> Result<bool> {
    let executable = env::current_exe().map_err(err)?;
    let install = executable.parent().ok_or("找不到应用安装目录")?;
    let updater = install.join("updater");
    if !updater.join("current.json").try_exists().map_err(err)? {
        return Ok(false);
    }
    let launcher = updater.join("launch-classroom.ps1");
    let public_key = updater.join("trusted-public.xml");
    if !launcher.is_file() || !public_key.is_file() {
        return Err("受管启动配置缺少启动脚本或可信公钥。请修复安装后重试。".into());
    }
    let system_root = env::var_os("SystemRoot").ok_or("找不到 Windows 系统目录")?;
    let powershell = Path::new(&system_root).join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let result = Command::new(powershell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(launcher)
        .arg("-UpdateRoot")
        .arg(updater)
        .arg("-TrustedPublicKey")
        .arg(public_key)
        .args(["-Action", "Launch", "-CallerPid"])
        .arg(std::process::id().to_string())
        .creation_flags(0x08000000)
        .output()
        .map_err(err)?;
    if !result.status.success() {
        eprintln!("{}", String::from_utf8_lossy(&result.stderr));
        return Err("受管程序启动失败。请检查签名、课堂库兼容性或是否已有程序正在运行。".into());
    }
    Ok(true)
}

pub(super) fn health_check(snapshot: &Path, expected_schema: u32) -> Result<()> {
    let directory = env::current_exe().map_err(err)?;
    let directory = directory
        .parent()
        .ok_or("The candidate executable has no directory")?;
    if !directory.join("worker.py").is_file() || !directory.join("cloud_api.py").is_file() {
        return Err("Candidate worker files are missing".into());
    }
    let python = Command::new(directory.join("runtime/python.exe"))
        .args(["-I", "-B", "-c", "import json, sqlite3; assert sqlite3.connect(':memory:').execute('SELECT 1').fetchone() == (1,)"])
        .creation_flags(0x08000000)
        .status()
        .map_err(err)?;
    if !python.success() {
        return Err("The candidate Python runtime failed its startup check".into());
    }
    check_snapshot(snapshot, expected_schema)
}

pub(super) fn check_library(
    database: &Path,
    expected_schema: u32,
    require_idle: bool,
) -> Result<()> {
    let db =
        Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
    let version: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(err)?;
    if version != expected_schema {
        return Err(format!(
            "Library schema {version} differs from the slot's verified schema {expected_schema}"
        ));
    }
    db.prepare("SELECT id, data FROM lessons LIMIT 0")
        .map_err(err)?;
    if require_idle
        && db
            .query_row("SELECT EXISTS(SELECT 1 FROM jobs)", [], |row| {
                row.get::<_, bool>(0)
            })
            .map_err(err)?
    {
        return Err("Finish queued classroom tasks before switching program slots".into());
    }
    Ok(())
}

fn check_snapshot(snapshot: &Path, expected_schema: u32) -> Result<()> {
    let source =
        Connection::open_with_flags(snapshot, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
    let mut memory = Connection::open_in_memory().map_err(err)?;
    {
        let backup = Backup::new(&source, &mut memory).map_err(err)?;
        if !matches!(backup.step(-1).map_err(err)?, StepResult::Done) {
            return Err("The SQLite snapshot is busy or incomplete".into());
        }
    }
    // 迁移**前**的版本必须正好是清单声明的那一版——这证明快照确实是它说的东西。
    let original: u32 = memory
        .pragma_query_value(None, "user_version", |record| record.get(0))
        .map_err(err)?;
    if original != expected_schema {
        return Err(format!(
            "Candidate snapshot is schema {original} but the manifest declares {expected_schema}"
        ));
    }

    let before: i64 = memory
        .query_row("SELECT COUNT(*) FROM lessons", [], |record| record.get(0))
        .map_err(err)?;
    classroom_storage::migrate_library_schema(&mut memory, None)?;
    let after: i64 = memory
        .query_row("SELECT COUNT(*) FROM lessons", [], |record| record.get(0))
        .map_err(err)?;
    let integrity: String = memory
        .pragma_query_value(None, "quick_check", |row| row.get(0))
        .map_err(err)?;
    let migrated_schema: u32 = memory
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(err)?;
    // 迁移**后**必须收敛到当前版本，而不是清单声明的源版本。原来这里比的是
    // `expected_schema`，于是从 Schema 5 起这个断言必然失败：迁移把库带到 7，
    // 而清单说的是 4。它检查的那件事（"能不能升到我们能跑的版本"）和
    // 「快照是不是它说的那一版」是两件事，现在分开验。
    if before != after || integrity != "ok" || migrated_schema != classroom_storage::SCHEMA_VERSION {
        return Err(format!(
            "Candidate database migration failed its integrity check \
             (rows {before}->{after}, integrity {integrity}, schema {migrated_schema} vs current {})",
            classroom_storage::SCHEMA_VERSION
        ));
    }
    Ok(())
}
