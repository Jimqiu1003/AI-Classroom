use super::{err, Result};
use rusqlite::{
    backup::{Backup, StepResult},
    Connection, OpenFlags,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

const DATABASE_NAME: &str = "classroom.db";
const PARTIAL_NAME: &str = "classroom.db.partial";

/// Copy the committed main database to a standalone snapshot in a new directory.
pub fn create_database_snapshot(source: &Connection, directory: &Path) -> Result<PathBuf> {
    if !source.is_autocommit() {
        return Err("Finish the source transaction before taking a snapshot".into());
    }

    fs::create_dir(directory).map_err(err)?;
    let partial = directory.join(PARTIAL_NAME);
    let published = directory.join(DATABASE_NAME);
    let result = copy_verified(source, &partial)
        .and_then(|()| fs::hard_link(&partial, &published).map_err(err));

    // Publication happens only after verification. A crash before it can leave
    // the partial name behind, which restore explicitly refuses.
    let _ = fs::remove_file(&partial);
    if let Err(error) = result {
        let _ = fs::remove_dir(directory);
        return Err(error);
    }
    Ok(published)
}

/// 把数据库复制到**指定文件路径**，目标目录可以已经存在。
///
/// `create_database_snapshot` 要求目标目录是新的——它服务的是「备份到一个新目录」。
/// 但把库内数据库搬到全局位置时，目标是 `AppData` 里一个固定文件名，目录早就有了。
/// 两者的安全要求一样：先写 `.partial`、校验通过、再原子改名。
pub fn copy_database_to(source: &Connection, target: &Path) -> Result<()> {
    if !source.is_autocommit() {
        return Err("Finish the source transaction before taking a snapshot".into());
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(err)?;
    }
    let partial = target.with_extension("db.partial");
    let _ = fs::remove_file(&partial);
    let result = copy_verified(source, &partial)
        .and_then(|()| fs::rename(&partial, target).map_err(err));
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

/// Restore a published snapshot into a new directory, leaving the input intact.
pub fn restore_database_snapshot(snapshot: &Path, directory: &Path) -> Result<PathBuf> {
    if snapshot
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("partial"))
    {
        return Err("Cannot restore an unpublished snapshot".into());
    }
    let source =
        Connection::open_with_flags(snapshot, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
    create_database_snapshot(&source, directory)
}

fn copy_verified(source: &Connection, partial: &Path) -> Result<()> {
    let mut destination = Connection::open(partial).map_err(err)?;
    let backup = Backup::new(source, &mut destination).map_err(err)?;
    // A single step copies a consistent view. Return on contention so callers
    // can retry without an unbounded wait inside the storage layer.
    let outcome = backup.step(-1).map_err(err)?;
    drop(backup);
    if !matches!(outcome, StepResult::Done) {
        return Err(
            "SQLite snapshot could not complete; retry after database activity subsides".into(),
        );
    }

    // A standalone snapshot must not depend on WAL or shared-memory sidecars.
    let mode: String = destination
        .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
        .map_err(err)?;
    if mode != "delete" {
        return Err("Could not make the snapshot a standalone database".into());
    }
    let integrity: String = destination
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(err)?;
    if integrity != "ok" {
        return Err(format!("SQLite integrity check failed: {integrity}"));
    }
    destination
        .prepare("SELECT id, data FROM lessons LIMIT 0")
        .map_err(err)?;

    destination.close().map_err(|(_, error)| err(error))?;
    fs::OpenOptions::new()
        .write(true)
        .open(partial)
        .and_then(|file| file.sync_all())
        .map_err(err)
}
