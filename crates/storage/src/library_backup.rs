use super::{create_database_snapshot, err, restore_database_snapshot, save, Result};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;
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
        // 快照只读；登记备份要写回**外层**的 `db`，所以这里换个名字，别遮蔽它。
        let snapshot_db =
            Connection::open_with_flags(snapshot, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
        for (_, mut lesson) in lessons(&snapshot_db)? {
            relocate(&mut lesson, &manifest, &destination)?;
        }
        let marker = destination.join("manifest.partial");
        let mut file = File::create(&marker).map_err(err)?;
        serde_json::to_writer_pretty(&mut file, &manifest).map_err(err)?;
        file.sync_all().map_err(err)?;
        drop(file);
        fs::rename(marker, destination.join(MANIFEST)).map_err(err)?;

        // 登记到 `backup_sets` / `backup_objects`。
        //
        // 这不只是账本：`gc.rs` 的引用判定会查 `backup_objects`。没登记的备份里
        // 可能含有库里已不再引用、但仍需要靠备份恢复的对象，GC 会把它当孤儿删掉。
        // 所以这一步失败应当让备份失败，而不是吞掉。
        record_backup(db, &manifest, &destination)?;

        // 决策 2 的 Q23：额外放两份数据库在 `database/` 下。
        //
        // - `global.db`：全局快照。恢复之后还能看到这个库在整体里的位置。
        // - `library.db`：按 `library_id` 导出的子集，可以单独还原成一个能用的库。
        //
        // **旧的 `snapshot/classroom.db` 保留不动**。它已经被恢复路径验证过，
        // 为了目录结构整齐去改一条已经跑通的恢复流程，风险大于收益。这里只新增。
        let databases = destination.join("database");
        fs::create_dir_all(&databases).map_err(err)?;
        super::backup::copy_database_to(db, &databases.join("global.db"))?;

        let library_id: Option<String> = db
            .query_row(
                "SELECT id FROM libraries WHERE root_path = ?1",
                [manifest.source_root.to_string_lossy().to_string()],
                |row| row.get(0),
            )
            .ok();
        // 只有迁移过的库才有子集可导：`courses.library_id` 之类的列是迁移加上的，
        // 旧库既没有这些列也没有 `library_id` 归属。跳过而不是让备份失败——
        // 备份本身对旧库仍然有效。
        let migrated: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('courses') WHERE name = 'library_id')",
                [],
                |row| row.get(0),
            )
            .map_err(err)?;
        if let (true, Some(library_id)) = (migrated, library_id) {
            super::subset::export_library_subset(
                db,
                &library_id,
                &databases.join("library.db"),
            )?;
        }

        Ok(())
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
                // 已在事务里：`save` 会再开一层事务并被 SQLite 拒绝。
                super::write_lesson(&tx, &lesson)?;
            }
        }
        tx.commit().map_err(err)?;
        db.close().map_err(|(_, e)| err(e))?;
        fs::rename(staging, destination.join("database")).map_err(err)
    })
}

/// 把一次成功的备份登记进 `backup_sets` / `backup_objects`。
///
/// `manifest.files` 的值就是每个文件的 sha256，所以对象清单不用重新计算。
/// 只登记 `objects/` 下的文件——`assets/` 是旧布局，那些 hash 不是对象标识。
fn record_backup(db: &Connection, manifest: &Manifest, destination: &Path) -> Result<()> {
    // 老库（Schema 5 之前）没有这两张表。备份本身对它们仍然有效，只是没有账本——
    // 不能因此让备份失败。
    let has_ledger: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'backup_sets')",
            [],
            |row| row.get(0),
        )
        .map_err(err)?;
    if !has_ledger {
        return Ok(());
    }

    let backup_id = Uuid::new_v4().to_string();

    // 这次备份属于哪个库：按 `source_root` 反查。查不到就留空（允许备份一个还没
    // 登记的库，例如刚迁移完还没跑 Phase 3 的）。
    let library_id: Option<String> = db
        .query_row(
            "SELECT id FROM libraries WHERE root_path = ?1",
            [manifest.source_root.to_string_lossy().to_string()],
            |row| row.get(0),
        )
        .ok();

    let byte_size: i64 = manifest
        .files
        .keys()
        .filter_map(|relative| fs::metadata(destination.join(relative)).ok())
        .map(|meta| meta.len() as i64)
        .sum();

    db.execute(
        "INSERT INTO backup_sets
             (id, library_id, path, scope, state, manifest_json, byte_size, verified_at)
         VALUES(?1, ?2, ?3, 'full', 'verified', ?4, ?5, datetime('now'))",
        rusqlite::params![
            backup_id,
            library_id,
            destination.to_string_lossy().to_string(),
            serde_json::to_string(manifest).map_err(err)?,
            byte_size,
        ],
    )
    .map_err(err)?;

    for (relative, sha) in &manifest.files {
        // 只认 `objects/sha256/...`；`assets/` 下的 hash 属于旧布局，不是对象标识。
        if !relative.starts_with("objects") || sha.len() != 64 {
            continue;
        }
        let size = fs::metadata(destination.join(relative))
            .map(|meta| meta.len() as i64)
            .unwrap_or(0);
        db.execute(
            "INSERT OR IGNORE INTO backup_objects(backup_id, object_sha, byte_size)
             VALUES(?1, ?2, ?3)",
            rusqlite::params![backup_id, sha, size],
        )
        .map_err(err)?;
    }
    Ok(())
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

#[cfg(test)]
mod backup_ledger {
    use super::*;
    use crate::{gc, schema};
    use std::fs;
    use std::path::PathBuf;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("backup-ledger-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("临时目录");
        dir
    }

    /// 备份必须把对象登记进 `backup_objects`，否则 GC 会删掉只存在于备份里的对象。
    ///
    /// 这条是账本真正的用途：`gc::referenced_sha` 查三处——`assets.current_sha`、
    /// `asset_versions.object_sha`、`backup_objects.sha256`。少一处，那个来源的对象
    /// 就会被当成孤儿。
    #[test]
    fn a_backup_records_its_objects_and_that_protects_them_from_gc() {
        let root = scratch();
        let library_root = root.join("library");
        fs::create_dir_all(&library_root).unwrap();

        let mut db = Connection::open(library_root.join("classroom.db")).unwrap();
        schema::configure(&db).unwrap();
        schema::migrate_library_schema(&mut db, None).unwrap();

        // 造一个对象 + 一个引用它的资料。
        //
        // 文件名必须是**内容的真实 hash**——内容寻址的整个前提就是这个。
        // 第一次写这个测试时我随手用了 `"9".repeat(64)` 当文件名，而 `manifest`
        // 记的是内容 hash，两边对不上，于是 GC 仍把它当孤儿：测试暴露的是我的数据，
        // 不是代码。
        use sha2::{Digest, Sha256};
        let content = vec![7u8; 256];
        let sha = format!("{:x}", Sha256::digest(&content));
        let object = library_root.join("objects/sha256").join(&sha[..2]).join(format!("{sha}.mp3"));
        fs::create_dir_all(object.parent().unwrap()).unwrap();
        fs::write(&object, &content).unwrap();

        db.execute("INSERT INTO libraries(id,name,root_path) VALUES('lib','L',?1)",
                   [library_root.to_string_lossy().to_string()]).unwrap();
        db.execute(
            "INSERT INTO objects(sha256,byte_size,media_kind) VALUES(?1,256,'audio')", [&sha],
        ).unwrap();
        db.execute(
            "INSERT INTO assets(id,library_id,display_name,media_kind,current_sha)
             VALUES('A1','lib','a.mp3','audio',?1)", [&sha],
        ).unwrap();

        // 备份到库外。
        let destination = root.join("backup-1");
        backup_library(&db, &library_root, &destination).expect("备份");

        let sets: i64 = db.query_row("SELECT count(*) FROM backup_sets", [], |r| r.get(0)).unwrap();
        assert_eq!(sets, 1, "应当登记一次备份");
        let objects: i64 = db.query_row("SELECT count(*) FROM backup_objects", [], |r| r.get(0)).unwrap();
        assert_eq!(objects, 1, "备份里的对象应当被登记");

        // 现在把库里的引用全删掉——模拟「资料都清理了，但备份还在」。
        db.execute("DELETE FROM assets", []).unwrap();
        db.execute("DELETE FROM asset_versions", []).unwrap();

        // GC 不该把它当孤儿：backup_objects 仍然记着它。
        let report = gc::scan(&library_root, &db, false).expect("scan");
        assert!(
            report.orphans.is_empty(),
            "备份里有的对象不是孤儿，实际检出 {:?}",
            report.orphans
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_backup_ledger_survives_a_second_backup() {
        let root = scratch();
        let library_root = root.join("library");
        fs::create_dir_all(&library_root).unwrap();
        let mut db = Connection::open(library_root.join("classroom.db")).unwrap();
        schema::configure(&db).unwrap();
        schema::migrate_library_schema(&mut db, None).unwrap();
        db.execute("INSERT INTO libraries(id,name,root_path) VALUES('lib','L',?1)",
                   [library_root.to_string_lossy().to_string()]).unwrap();

        backup_library(&db, &library_root, &root.join("b1")).expect("第一次");
        backup_library(&db, &library_root, &root.join("b2")).expect("第二次");

        let sets: i64 = db.query_row("SELECT count(*) FROM backup_sets", [], |r| r.get(0)).unwrap();
        assert_eq!(sets, 2, "两次备份各登记一行");

        fs::remove_dir_all(&root).ok();
    }
}
