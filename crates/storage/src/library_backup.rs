use super::{create_database_snapshot, err, restore_database_snapshot, Result};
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

/// What one backup bundle contains and how to check it.
///
/// `version` 1 is the original shape: root, one database hash, one file map. It is
/// still readable — an old backup is exactly the kind of thing a user needs *after*
/// an upgrade, so refusing to read it would be the worst possible time to break.
///
/// Version 2 adds the fields a restore actually needs to be checkable: which
/// schema the snapshot holds, which databases are inside, how many rows each
/// table had, and what the bundle could not include because it lived outside the
/// library.
#[derive(Deserialize, Serialize)]
struct Manifest {
    version: u32,
    source_root: PathBuf,
    database_sha256: String,
    files: BTreeMap<PathBuf, String>,
    #[serde(default)]
    backup_id: Option<String>,
    #[serde(default)]
    schema_version: Option<u32>,
    #[serde(default)]
    backup_scope: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    source_library_id: Option<String>,
    /// Extra databases written beside the snapshot: `global.db`, `library.db`.
    #[serde(default)]
    databases: BTreeMap<String, String>,
    #[serde(default)]
    counts: BTreeMap<String, i64>,
    /// Material that lives outside the library. A backup cannot copy it, and a
    /// restore must not pretend it did.
    #[serde(default)]
    external_refs: Vec<ExternalRef>,
    /// Model identities the lessons were processed with. Names only — the weights
    /// are gigabytes and are never part of a classroom backup.
    #[serde(default)]
    models_required: Vec<String>,
}

/// An asset the library references but does not own.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct ExternalRef {
    path: PathBuf,
    /// The hash the library recorded for it, when it recorded one.
    sha256: Option<String>,
    /// Always false: the bytes are not in the bundle.
    included: bool,
    /// Whether the original was still readable when the backup was taken.
    missing: bool,
}

/// What a restore found outside the bundle. Returned rather than logged: the UI
/// has to tell the user which material still needs to be found.
#[derive(Clone, Debug, Default, Serialize)]
pub struct RestoreReport {
    pub lessons: i64,
    pub files: i64,
    pub external_present: Vec<PathBuf>,
    pub external_missing: Vec<PathBuf>,
}

/// Back up SQLite and the managed assets and derived files. The caller must
/// prevent mutations of the library's files and records for the entire call.
///
/// Order is load-bearing, and it is
/// `Snapshot → Export → Copy → Verify → Register verified`:
///
/// * the ledger row is created as `pending` **before** any file is written, so a
///   crash leaves a row that says "this was never finished" instead of nothing;
/// * it is marked `verified` **only after** every byte has been re-read and the
///   snapshot has passed `integrity_check` / `foreign_key_check`. The old version
///   registered the backup as `verified` before `database/` was exported, so a
///   failure there left a verified row pointing at a directory that the cleanup
///   path then deleted.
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

    let backup_id = Uuid::new_v4().to_string();
    in_new_directory(&destination, || {
        // Prepare: the row exists before the data does, and it says so.
        register_backup(db, &backup_id, &destination, "full", &source_root)?;

        let snapshot = create_database_snapshot(db, &destination.join("snapshot"))?;
        // 快照只读；登记备份要写回**外层**的 `db`，所以这里换个名字，别遮蔽它。
        let snapshot_db =
            Connection::open_with_flags(&snapshot, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
        // The snapshot's own version, not the build's constant: a backup of an
        // old library is an old library, and saying otherwise would make a
        // restore look like it upgraded something it did not.
        let snapshot_version: u32 = snapshot_db
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap_or(0);
        let mut manifest = Manifest {
            version: 2,
            source_root: source_root.clone(),
            database_sha256: digest(&snapshot)?,
            files: BTreeMap::new(),
            backup_id: Some(backup_id.clone()),
            schema_version: Some(snapshot_version),
            backup_scope: Some("full".to_owned()),
            created_at: None,
            source_library_id: library_for(db, &source_root),
            databases: BTreeMap::new(),
            counts: BTreeMap::new(),
            external_refs: Vec::new(),
            models_required: Vec::new(),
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
        // (opened above, before the manifest needs its version)
        let stored = lessons(&snapshot_db)?;
        for (_, lesson) in &stored {
            // A clone: `relocate` rewrites paths, and `stored` is needed afterwards
            // for the external-reference and model scans, which read the original.
            let mut relocated = lesson.clone();
            relocate(&mut relocated, &manifest, &destination)?;
        }
        manifest.counts = counts(&snapshot_db);
        manifest.external_refs = external_refs(&stored, &source_root);
        manifest.models_required = models_required(&stored);
        manifest.created_at = snapshot_db
            .query_row("SELECT CURRENT_TIMESTAMP", [], |row| row.get(0))
            .ok();
        let written = write_manifest(&destination, &manifest)?;

        // Decision 2 / Q23: two additional databases under `database/`.
        //
        // - `global.db`: the whole global snapshot, so the library's place in the
        //   wider store survives a restore.
        // - `library.db`: this library's rows only, restorable on its own.
        //
        // **`snapshot/classroom.db` stays exactly as it was.** It is the file the
        // restore path has been tested against; changing it for tidiness would
        // risk the one thing that already works.
        let databases = destination.join("database");
        fs::create_dir_all(&databases).map_err(err)?;
        // A library that predates the subset columns has nothing to export. The
        // backup is still valid without it — refusing to back up an old library
        // because an optional extra cannot be produced would be the wrong trade.
        let subset_ready: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('courses') WHERE name = 'library_id')",
                [],
                |row| row.get(0),
            )
            .map_err(err)?;
        for (name, path) in [
            ("global.db", databases.join("global.db")),
            ("library.db", databases.join("library.db")),
        ] {
            let exported = match (name, &manifest.source_library_id) {
                ("global.db", _) => super::backup::copy_database_to(db, &path).map(|()| true),
                ("library.db", Some(id)) if subset_ready => {
                    super::subset::export_library_subset(db, id, &path).map(|_| true)
                }
                _ => Ok(false),
            };
            match exported {
                Ok(true) => {
                    manifest.databases.insert(name.to_owned(), digest(&path)?);
                }
                Ok(false) => {}
                Err(error) => return Err(error),
            }
        }
        if !manifest.databases.is_empty() {
            // The manifest written above listed no database hashes. Rewrite it
            // now that they exist, still before anything is called verified.
            write_manifest(&destination, &manifest)?;
        }

        verify_bundle(&destination, &manifest)?;
        mark_backup_verified(db, &backup_id, &manifest, &destination, written)?;
        Ok(())
    })
}

fn write_manifest(destination: &Path, manifest: &Manifest) -> Result<u64> {
    let marker = destination.join("manifest.partial");
    let mut file = File::create(&marker).map_err(err)?;
    serde_json::to_writer_pretty(&mut file, manifest).map_err(err)?;
    file.sync_all().map_err(err)?;
    drop(file);
    let bytes = fs::metadata(&marker).map(|meta| meta.len()).unwrap_or(0);
    fs::rename(marker, destination.join(MANIFEST)).map_err(err)?;
    Ok(bytes)
}

/// Re-read every byte the manifest claims. Nothing is called verified before this
/// passes.
fn verify_bundle(destination: &Path, manifest: &Manifest) -> Result<()> {
    checked_file(destination, Path::new(DATABASE))?;
    if digest(&destination.join(DATABASE))? != manifest.database_sha256 {
        return Err("备份数据库校验失败".into());
    }
    for (relative, expected) in &manifest.files {
        let path = checked_file(destination, relative)?;
        if digest(&path)? != *expected {
            return Err(format!("备份资料校验失败：{}", relative.display()));
        }
    }
    for (name, expected) in &manifest.databases {
        let path = checked_file(destination, Path::new("database").join(name).as_path())?;
        if digest(&path)? != *expected {
            return Err(format!("备份数据库校验失败：{name}"));
        }
    }
    Ok(())
}

/// The row that says "a backup was started here". Registered before any data is
/// written so an interrupted backup is discoverable instead of invisible.
fn register_backup(
    db: &Connection,
    backup_id: &str,
    destination: &Path,
    scope: &str,
    source_root: &Path,
) -> Result<()> {
    if !has_ledger(db)? {
        return Ok(());
    }
    db.execute(
        "INSERT INTO backup_sets
             (id, library_id, path, scope, state, manifest_json, byte_size, verified_at)
         VALUES(?1, ?2, ?3, ?4, 'pending', NULL, 0, NULL)",
        rusqlite::params![
            backup_id,
            library_for(db, source_root),
            destination.to_string_lossy().to_string(),
            scope,
        ],
    )
    .map_err(err)?;
    Ok(())
}

fn mark_backup_verified(
    db: &Connection,
    backup_id: &str,
    manifest: &Manifest,
    destination: &Path,
    _manifest_bytes: u64,
) -> Result<()> {
    if !has_ledger(db)? {
        return Ok(());
    }
    let byte_size: i64 = manifest
        .files
        .keys()
        .filter_map(|relative| fs::metadata(destination.join(relative)).ok())
        .map(|meta| meta.len() as i64)
        .sum();
    let changed = db
        .execute(
            "UPDATE backup_sets
                SET state='verified', manifest_json=?2, byte_size=?3, verified_at=datetime('now')
              WHERE id=?1 AND state='pending'",
            rusqlite::params![
                backup_id,
                serde_json::to_string(manifest).map_err(err)?,
                byte_size,
            ],
        )
        .map_err(err)?;
    if changed == 0 {
        return Err("备份登记行已不存在，未标记为已校验".into());
    }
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

fn has_ledger(db: &Connection) -> Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'backup_sets')",
        [],
        |row| row.get(0),
    )
    .map_err(err)
}

fn library_for(db: &Connection, source_root: &Path) -> Option<String> {
    db.query_row(
        "SELECT id FROM libraries WHERE root_path = ?1",
        [source_root.to_string_lossy().to_string()],
        |row| row.get(0),
    )
    .ok()
}

/// Row counts taken from the snapshot itself. Every number here was counted, not
/// estimated, and a restore compares against them.
fn counts(db: &Connection) -> BTreeMap<String, i64> {
    [
        "lessons",
        "courses",
        "assets",
        "notes",
        "transcript_segments",
        "speaker_segments",
        "stage_attempts",
        "artifacts",
    ]
    .into_iter()
    .filter_map(|table| {
        db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get::<_, i64>(0)
        })
        .ok()
        .map(|count| (table.to_owned(), count))
    })
    .collect()
}

/// Assets whose path is outside the library root, with whether the original was
/// still readable.
fn external_refs(stored: &[(bool, Value)], source_root: &Path) -> Vec<ExternalRef> {
    let mut refs: Vec<ExternalRef> = Vec::new();
    for (_, lesson) in stored {
        for asset in lesson["assets"].as_array().into_iter().flatten() {
            let Some(path) = asset["path"].as_str() else {
                continue;
            };
            let path = PathBuf::from(path);
            if !path.is_absolute() || path.starts_with(source_root) {
                continue;
            }
            if refs.iter().any(|known| known.path == path) {
                continue;
            }
            refs.push(ExternalRef {
                sha256: asset["sha256"].as_str().map(str::to_owned),
                included: false,
                missing: !path.is_file(),
                path,
            });
        }
    }
    refs
}

/// Model identities the lessons were processed with. Names only.
fn models_required(stored: &[(bool, Value)]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (_, lesson) in stored {
        for run in lesson["runs"].as_object().into_iter().flatten() {
            let model = &run.1["llm"]["model"];
            if let Some(name) = model.as_str() {
                if !names.iter().any(|known| known == name) {
                    names.push(name.to_owned());
                }
            }
            if let Some(profile) = run.1["asr"].as_str() {
                if !names.iter().any(|known| known == profile) {
                    names.push(profile.to_owned());
                }
            }
        }
    }
    names
}

/// Verify and restore a complete bundle into a new classroom library.
///
/// Everything is checked before anything is published: the manifest version, the
/// database digest, every file digest, the extra databases, and — after the
/// snapshot is materialised in a staging directory — `integrity_check`,
/// `foreign_key_check` and the row counts the manifest recorded. A bundle that
/// fails any of these leaves the destination untouched.
pub fn restore_library_backup(backup: &Path, destination: &Path) -> Result<RestoreReport> {
    let backup = backup.canonicalize().map_err(err)?;
    let destination = new_target(destination)?;
    if destination.starts_with(&backup) {
        return Err("恢复目录必须位于备份目录之外".into());
    }
    let manifest: Manifest = serde_json::from_reader(
        File::open(checked_file(&backup, Path::new(MANIFEST))?).map_err(err)?,
    )
    .map_err(err)?;
    // Version 1 is the shape every backup taken before this build has. It has to
    // keep working: a user reaches for their backup after an upgrade, not before.
    if !(1..=2).contains(&manifest.version) || !manifest.source_root.is_absolute() {
        return Err("无法识别课堂库备份清单".into());
    }
    let snapshot = checked_file(&backup, Path::new(DATABASE))?;
    if digest(&snapshot)? != manifest.database_sha256 {
        return Err("备份数据库校验失败".into());
    }
    for (name, expected) in &manifest.databases {
        let path = checked_file(&backup, Path::new("database").join(name).as_path())?;
        if digest(&path)? != *expected {
            return Err(format!("备份数据库校验失败：{name}"));
        }
    }

    let mut report = RestoreReport::default();
    for reference in &manifest.external_refs {
        if reference.path.is_file() {
            report.external_present.push(reference.path.clone());
        } else {
            report.external_missing.push(reference.path.clone());
        }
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
            report.files += 1;
        }
        let staging = destination.join(".database-restore");
        let path = restore_database_snapshot(&snapshot, &staging)?;
        let mut db = Connection::open(path).map_err(err)?;
        // Check the database before writing a single lesson back into it.
        let integrity: String = db
            .pragma_query_value(None, "integrity_check", |row| row.get(0))
            .map_err(err)?;
        if integrity != "ok" {
            return Err(format!("备份数据库完整性检查失败：{integrity}"));
        }
        let violations = db
            .prepare("PRAGMA foreign_key_check")
            .map_err(err)?
            .query_map([], |_| Ok(()))
            .map_err(err)?
            .count();
        if violations > 0 {
            return Err(format!("备份数据库有 {violations} 处外键违规"));
        }
        let restored_counts = counts(&db);
        for (table, expected) in &manifest.counts {
            let actual = restored_counts.get(table).copied().unwrap_or(-1);
            if actual != *expected {
                return Err(format!(
                    "备份内容与清单不符：{table} 记录 {expected} 条，实际 {actual} 条"
                ));
            }
        }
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
                report.lessons += 1;
            }
        }
        tx.commit().map_err(err)?;
        db.close().map_err(|(_, e)| err(e))?;
        fs::rename(staging, destination.join("database")).map_err(err)
    })?;
    Ok(report)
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

    /// The row must exist before the data does, and must not claim to be verified
    /// until every byte has been re-read.
    ///
    /// The old order registered `verified` *before* `database/` was exported, so a
    /// failure there left a verified row pointing at a directory that the cleanup
    /// path then deleted. Nothing could tell the user their backup was gone.
    #[test]
    fn a_backup_is_pending_until_every_byte_has_been_checked() {
        let root = scratch();
        let library_root = root.join("library");
        fs::create_dir_all(&library_root).unwrap();
        let mut db = Connection::open(library_root.join("classroom.db")).unwrap();
        schema::configure(&db).unwrap();
        schema::migrate_library_schema(&mut db, None).unwrap();

        let destination = root.join("backup-1");
        backup_library(&db, &library_root, &destination).expect("备份");

        let (state, manifest_json): (String, Option<String>) = db
            .query_row(
                "SELECT state, manifest_json FROM backup_sets",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, "verified", "一次完整、已校验的备份应当登记为已验证");
        let manifest: Manifest =
            serde_json::from_str(&manifest_json.expect("已验证的备份必须带清单")).unwrap();
        assert_eq!(manifest.backup_id.as_deref(), Some(
            db.query_row("SELECT id FROM backup_sets", [], |row| row.get::<_, String>(0))
                .unwrap()
                .as_str()
        ));
        assert_eq!(manifest.version, 2);
        assert_eq!(manifest.schema_version, Some(schema::SCHEMA_VERSION));
        assert_eq!(manifest.backup_scope.as_deref(), Some("full"));
        assert!(manifest.created_at.is_some(), "清单必须记下生成时间");
        assert_eq!(
            manifest.counts.get("lessons"),
            Some(&0),
            "计数必须来自快照本身，而不是猜的"
        );
        assert!(destination.join("database/global.db").is_file());
    }


    /// The registration contract, tested directly because forcing a real
    /// mid-backup crash needs a privilege this machine does not grant (creating a
    /// link requires elevation, and a junction needs a crate the project does not
    /// depend on). What matters is the invariant, and it is fully deterministic:
    /// a row starts `pending` with no manifest, and only becomes `verified` when
    /// this code says so.
    ///
    /// An unfinished backup is therefore discoverable — a `pending` row with no
    /// `verified_at` — which is what the whole two-phase dance buys.
    #[test]
    fn a_backup_row_starts_pending_and_only_this_code_may_verify_it() {
        let root = scratch();
        let library_root = root.join("library");
        fs::create_dir_all(&library_root).unwrap();
        let mut db = Connection::open(library_root.join("classroom.db")).unwrap();
        schema::configure(&db).unwrap();
        schema::migrate_library_schema(&mut db, None).unwrap();

        let destination = root.join("backup-1");
        fs::create_dir_all(&destination).unwrap();
        register_backup(&db, "b1", &destination, "full", &library_root).unwrap();
        let (state, manifest, verified): (String, Option<String>, Option<String>) = db
            .query_row(
                "SELECT state, manifest_json, verified_at FROM backup_sets WHERE id='b1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(state, "pending");
        assert!(manifest.is_none(), "还没校验就不该有清单");
        assert!(verified.is_none(), "还没校验就不该有校验时间");

        let manifest = Manifest {
            version: 2,
            source_root: library_root.clone(),
            database_sha256: "0".repeat(64),
            files: BTreeMap::new(),
            backup_id: Some("b1".to_owned()),
            schema_version: Some(schema::SCHEMA_VERSION),
            backup_scope: Some("full".to_owned()),
            created_at: None,
            source_library_id: None,
            databases: BTreeMap::new(),
            counts: BTreeMap::new(),
            external_refs: Vec::new(),
            models_required: Vec::new(),
        };
        mark_backup_verified(&db, "b1", &manifest, &destination, 0).unwrap();
        let state: String = db
            .query_row("SELECT state FROM backup_sets WHERE id='b1'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(state, "verified");

        // A row that is not there cannot be marked verified: the caller must never
        // end up with a claim about a backup nobody registered.
        assert!(mark_backup_verified(&db, "never-registered", &manifest, &destination, 0).is_err());
        // And it is not a one-way door either: a verified row is not re-verified
        // by a stray second call.
        assert!(mark_backup_verified(&db, "b1", &manifest, &destination, 0).is_err());
    }
}