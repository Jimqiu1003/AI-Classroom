use super::{create_database_snapshot, err, restore_database_snapshot, save, Result};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

const MANIFEST: &str = "manifest.json";
const DATABASE: &str = "snapshot/classroom.db";

#[derive(Deserialize, Serialize)]
struct Manifest {
    version: u32,
    source_root: PathBuf,
    database_sha256: String,
    files: BTreeMap<PathBuf, String>,
}

/// Back up SQLite and the managed assets and derived files. The caller must
/// prevent mutations of the library's files and records for the entire call.
pub fn backup_library(db: &Connection, root: &Path, destination: &Path) -> Result<()> {
    let canonical_root = root.canonicalize().map_err(err)?;
    let destination = new_target(destination)?;
    if destination.starts_with(&canonical_root) {
        return Err("备份目录必须位于课堂库之外".into());
    }
    let source_root = if root.is_absolute() {
        root.to_owned()
    } else {
        return Err("课堂库路径必须是绝对路径".into());
    };

    in_new_directory(&destination, || {
        let snapshot = create_database_snapshot(db, &destination.join("snapshot"))?;
        let mut manifest = Manifest {
            version: 1,
            source_root,
            database_sha256: digest(&snapshot)?,
            files: BTreeMap::new(),
        };
        // `objects` 是内容寻址后的素材主目录（source.rs 的 object_path）；
        // `assets` 只为旧库兼容仍然备份——迁移 PR 之前两种布局会同时存在。
        // `staging` 是写入中间态，不进备份。
        for directory in ["assets", "objects", "derived"] {
            let source = root.join(directory);
            if source.try_exists().map_err(err)? {
                collect_files(root, &source, &destination, &mut manifest.files)?;
            }
        }
        let db =
            Connection::open_with_flags(snapshot, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
        for (_, mut lesson) in lessons(&db)? {
            relocate(&mut lesson, &manifest, &destination)?;
        }
        let marker = destination.join("manifest.partial");
        let mut file = File::create(&marker).map_err(err)?;
        serde_json::to_writer_pretty(&mut file, &manifest).map_err(err)?;
        file.sync_all().map_err(err)?;
        drop(file);
        fs::rename(marker, destination.join(MANIFEST)).map_err(err)
    })
}

/// Verify and restore a complete bundle into a new classroom library.
pub fn restore_library_backup(backup: &Path, destination: &Path) -> Result<()> {
    let backup = backup.canonicalize().map_err(err)?;
    let destination = new_target(destination)?;
    if destination.starts_with(&backup) {
        return Err("恢复目录必须位于备份目录之外".into());
    }
    let manifest: Manifest = serde_json::from_reader(
        File::open(checked_file(&backup, Path::new(MANIFEST))?).map_err(err)?,
    )
    .map_err(err)?;
    if manifest.version != 1 || !manifest.source_root.is_absolute() {
        return Err("无法识别课堂库备份清单".into());
    }
    let snapshot = checked_file(&backup, Path::new(DATABASE))?;
    if digest(&snapshot)? != manifest.database_sha256 {
        return Err("备份数据库校验失败".into());
    }

    in_new_directory(&destination, || {
        for (relative, expected) in &manifest.files {
            if !managed_path(relative) {
                return Err("备份清单包含无效资料路径".into());
            }
            let source = checked_file(&backup, relative)?;
            let target = destination.join(relative);
            if copy_file(&source, &target)? != *expected {
                return Err(format!("备份资料校验失败：{}", relative.display()));
            }
        }
        let staging = destination.join(".database-restore");
        let path = restore_database_snapshot(&snapshot, &staging)?;
        let mut db = Connection::open(path).map_err(err)?;
        let tx = db.transaction().map_err(err)?;
        for (removed, mut lesson) in lessons(&tx)? {
            relocate(&mut lesson, &manifest, &destination)?;
            if removed {
                tx.execute(
                    "UPDATE removed_lessons SET data=?1 WHERE id=?2",
                    rusqlite::params![lesson.to_string(), lesson["id"].as_str()],
                )
                .map_err(err)?;
            } else {
                save(&tx, &lesson)?;
            }
        }
        tx.commit().map_err(err)?;
        db.close().map_err(|(_, e)| err(e))?;
        fs::rename(staging, destination.join("database")).map_err(err)
    })
}

fn new_target(path: &Path) -> Result<PathBuf> {
    let name = path.file_name().ok_or("需要新目录路径")?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(parent.canonicalize().map_err(err)?.join(name))
}

fn in_new_directory(path: &Path, operation: impl FnOnce() -> Result<()>) -> Result<()> {
    fs::create_dir(path).map_err(err)?;
    let result = operation();
    if result.is_err() {
        let _ = fs::remove_dir_all(path);
    }
    result
}

fn collect_files(
    root: &Path,
    source: &Path,
    destination: &Path,
    files: &mut BTreeMap<PathBuf, String>,
) -> Result<()> {
    let metadata = fs::symlink_metadata(source).map_err(err)?;
    if is_link(&metadata) {
        return Err(format!("课堂资料包含链接或重解析点：{}", source.display()));
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(source).map_err(err)? {
            collect_files(root, &entry.map_err(err)?.path(), destination, files)?;
        }
    } else if metadata.is_file() {
        let relative = source.strip_prefix(root).map_err(err)?;
        files.insert(
            relative.to_owned(),
            copy_file(source, &destination.join(relative))?,
        );
    } else {
        return Err(format!("课堂资料不是普通文件：{}", source.display()));
    }
    Ok(())
}

pub(crate) fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn checked_file(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut path = root.to_owned();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err("无效备份路径".into());
        };
        path.push(name);
        if is_link(&fs::symlink_metadata(&path).map_err(err)?) {
            return Err("备份文件不能通过链接读取".into());
        }
    }
    if !path.is_file() {
        return Err("备份文件缺失".into());
    }
    Ok(path)
}

fn managed_path(path: &Path) -> bool {
    path.components().all(|component| match component {
        Component::Normal(name) => name
            .to_str()
            .is_some_and(|name| !name.contains(':') && !name.ends_with(['.', ' '])),
        _ => false,
    }) && (path.starts_with("assets")
        || path.starts_with("objects")
        || path.starts_with("derived"))
}

fn digest(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path).map_err(err)?, &mut hash).map_err(err)?;
    Ok(format!("{:x}", hash.finalize()))
}

fn copy_file(source: &Path, target: &Path) -> Result<String> {
    fs::create_dir_all(target.parent().ok_or("无效资料路径")?).map_err(err)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(err)?;
    io::copy(&mut File::open(source).map_err(err)?, &mut output).map_err(err)?;
    output.flush().map_err(err)?;
    output.sync_all().map_err(err)?;
    drop(output);
    digest(target)
}

fn lessons(db: &Connection) -> Result<Vec<(bool, Value)>> {
    let has_removed: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='removed_lessons')",
            [],
            |row| row.get(0),
        )
        .map_err(err)?;
    let sql = if has_removed {
        "SELECT false, data FROM lessons UNION ALL SELECT true, data FROM removed_lessons"
    } else {
        "SELECT false, data FROM lessons"
    };
    let mut stmt = db.prepare(sql).map_err(err)?;
    let raw = stmt
        .query_map([], |row| {
            Ok((row.get::<_, bool>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(err)?;
    raw.map(|row| {
        let (removed, raw) = row.map_err(err)?;
        let lesson = serde_json::from_str(&raw).map_err(err)?;
        Ok((removed, lesson))
    })
    .collect()
}

fn relocate(lesson: &mut Value, manifest: &Manifest, root: &Path) -> Result<()> {
    let map = |value: &mut Value, expected_hash: Option<&str>| -> Result<()> {
        let original = Path::new(value.as_str().ok_or("无效资料路径")?);
        if !original.is_absolute() {
            return Err("备份暂不支持相对资料路径".into());
        }
        if let Ok(relative) = original.strip_prefix(&manifest.source_root) {
            let hash = manifest
                .files
                .get(relative)
                .ok_or_else(|| format!("课堂库中的资料未包含在备份中：{}", relative.display()))?;
            if expected_hash.is_some_and(|expected| !expected.eq_ignore_ascii_case(hash)) {
                return Err(format!(
                    "课堂原件与已登记的哈希不符：{}",
                    relative.display()
                ));
            }
            *value = serde_json::to_value(root.join(relative)).map_err(err)?;
        }
        Ok(())
    };

    for asset in lesson["assets"].as_array_mut().into_iter().flatten() {
        let expected = asset["sha256"].as_str().map(str::to_owned);
        map(&mut asset["path"], expected.as_deref())?;
    }
    if let Some(results) = lesson["results"].as_object_mut() {
        for (key, result) in results {
            if key.ends_with("/vision") {
                for page in result.as_array_mut().into_iter().flatten() {
                    if let Some(preview) = page.get_mut("preview") {
                        map(preview, None)?;
                    }
                }
            }
        }
    }
    Ok(())
}
