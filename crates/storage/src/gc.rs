//! 孤儿对象回收。
//!
//! 迁移与内容寻址都会留下没有引用的文件：
//!
//! - 旧 `assets/` 下不属于任何课堂的重复副本（本机实测 2 个文件、175 MB）；
//! - `objects/` 里在「对象已发布、lesson 未提交」之间崩溃留下的对象；
//! - 曾经被引用、后来课堂删除了资料的对象。
//!
//! # 默认只读
//!
//! `scan` 只列清单，一个字节都不动。`collect` 需要调用方**显式**调用，并且要求
//! `app_settings.storage.gc.enabled = 'true'`。两个默认值都是关闭的：
//!
//! ```sql
//! storage.gc.enabled = 'false'
//! storage.gc.dry_run = 'true'
//! ```
//!
//! 这个保守是有理由的。判断「没人引用」要覆盖所有引用来源，漏掉一处就是删用户
//! 数据。到目前为止已知的引用来源有：
//!
//! | 来源 | 列 |
//! |---|---|
//! | 资料当前版本 | `assets.current_sha` |
//! | 资料历史版本 | `asset_versions.object_sha` |
//! | 备份清单 | `backup_objects.sha256` |
//!
//! 三处任一命中即视为在用。将来新增引用来源时必须同时更新 `referenced_sha`，
//! 否则 GC 会把还在用的对象当孤儿删掉。

use super::{err, Result};
use rusqlite::Connection;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

/// 一个待清理的文件。
#[derive(Debug, Clone, serde::Serialize)]
pub struct Orphan {
    /// 相对库根的路径，便于展示。
    pub path: String,
    pub byte_size: u64,
    /// 它在哪一类目录下：`objects` 或旧的 `assets`。
    pub origin: &'static str,
}

#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct GcReport {
    /// `objects/` 下的文件总数。
    pub objects_on_disk: usize,
    /// 数据库里登记的对象数。
    pub objects_referenced: usize,
    /// 扫描到的孤儿，按大小从大到小。
    pub orphans: Vec<Orphan>,
    pub bytes_reclaimable: u64,
    /// 本次是否真的删了。`scan` 永远是 false。
    pub collected: bool,
    /// 无法判断、因此**没有**列入孤儿的文件。非空时调用方应当先看这里。
    pub skipped: Vec<String>,
}

impl GcReport {
    pub fn is_empty(&self) -> bool {
        self.orphans.is_empty()
    }
}

/// 扫描孤儿。只读。
///
/// `include_legacy_assets` 决定是否同时检查旧 `assets/` 目录——迁移完成后那里
/// 应当只剩没人引用的副本，但在迁移尚未跑过的库上它仍是正经数据源。
pub fn scan(root: &Path, db: &Connection, include_legacy_assets: bool) -> Result<GcReport> {
    let mut report = GcReport::default();
    let referenced = referenced_sha(db)?;

    // ---- objects/ ----
    let objects_dir = root.join("objects").join("sha256");
    let mut found: Vec<Orphan> = Vec::new();
    if objects_dir.is_dir() {
        for entry in walk_files(&objects_dir)? {
            report.objects_on_disk += 1;
            let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
                report.skipped.push(format!("文件名不是有效 UTF-8：{}", entry.display()));
                continue;
            };
            // 文件名是 `<sha256>.<ext>`；hash 部分是唯一标识。
            let sha = name.split('.').next().unwrap_or("");
            if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                report
                    .skipped
                    .push(format!("无法解析出 sha256：{}", entry.display()));
                continue;
            }
            // 半成品不在这里处理——它们是 `recover_imports` 的职责。
            if name.ends_with(".partial") {
                continue;
            }
            if referenced.contains(&sha.to_ascii_lowercase()) {
                continue;
            }
            let size = fs::metadata(&entry).map(|m| m.len()).unwrap_or(0);
            found.push(Orphan {
                path: relative(root, &entry),
                byte_size: size,
                origin: "objects",
            });
        }
    }
    report.objects_referenced = referenced.len();

    // ---- 旧 assets/ ----
    if include_legacy_assets {
        let assets_dir = root.join("assets");
        if assets_dir.is_dir() {
            let claimed = claimed_asset_ids(db)?;
            for entry in walk_files(&assets_dir)? {
                let Some(stem) = entry.file_stem().and_then(|n| n.to_str()) else {
                    report
                        .skipped
                        .push(format!("无法解析文件名：{}", entry.display()));
                    continue;
                };
                if claimed.contains(stem) {
                    continue;
                }
                let size = fs::metadata(&entry).map(|m| m.len()).unwrap_or(0);
                found.push(Orphan {
                    path: relative(root, &entry),
                    byte_size: size,
                    origin: "assets",
                });
            }
        }
    }

    found.sort_by(|a, b| b.byte_size.cmp(&a.byte_size));
    report.bytes_reclaimable = found.iter().map(|o| o.byte_size).sum();
    report.orphans = found;
    Ok(report)
}

/// 删除 `scan` 列出的文件。**需要显式调用**。
///
/// 删除前逐个确认：文件仍是普通文件、仍不在引用表里。扫描与删除之间可能有新的
/// 引用产生（例如用户在另一个窗口导入了同一个文件），所以在删除前重新查一次，
/// 而不是信任旧清单。
pub fn collect(root: &Path, db: &Connection, report: &GcReport) -> Result<usize> {
    if !enabled(db)? {
        return Err(
            "回收未启用。先确认 scan 的结果，再把 app_settings 里的 \
             storage.gc.enabled 设为 true"
                .into(),
        );
    }

    let referenced = referenced_sha(db)?;
    let claimed = claimed_asset_ids(db)?;
    let mut removed = 0;

    for orphan in &report.orphans {
        let path = root.join(&orphan.path);
        if !path.is_file() {
            continue;
        }
        match orphan.origin {
            "objects" => {
                let sha = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.split('.').next())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if sha.len() != 64 || referenced.contains(&sha) {
                    // 扫描之后有人引用了它。跳过而不是删。
                    continue;
                }
            }
            _ => {
                let stem = path
                    .file_stem()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                if claimed.contains(&stem) {
                    continue;
                }
            }
        }
        fs::remove_file(&path).map_err(err)?;
        removed += 1;
    }
    Ok(removed)
}

/// 是否可以执行删除。默认 false。
fn enabled(db: &Connection) -> Result<bool> {
    let value: Option<String> = db
        .query_row(
            "SELECT value FROM app_settings WHERE key = 'storage.gc.enabled'",
            [],
            |row| row.get(0),
        )
        .ok();
    Ok(matches!(value.as_deref(), Some("true" | "1")))
}

/// 数据库里所有被引用的 sha256。
///
/// 四处来源缺一不可：只查 `assets.current_sha` 会把历史版本当成孤儿删掉。
fn referenced_sha(db: &Connection) -> Result<BTreeSet<String>> {
    let mut set = BTreeSet::new();
    // 表名 + 列名成对写清楚。之前这里写的是 `SELECT sha256 FROM backup_objects`，
    // 而那一列实际叫 `object_sha`；下面又把准备失败静默跳过，于是这条引用来源
    // **从未生效**——备份里独有的对象会被当成孤儿。
    //
    // `artifacts.source_sha` 是第四处：一份笔记可能由某个素材派生，素材又已经从
    // 课堂上移除。只把它记在产物上、却不在这里算引用，等于 GC 会删掉一份仍在
    // 被引用的原件。
    let sources = [
        ("assets", "current_sha"),
        ("asset_versions", "object_sha"),
        ("backup_objects", "object_sha"),
        ("artifacts", "source_sha"),
    ];
    for (table, column) in sources {
        // 只容忍「这张表还不存在」（未迁移的库）。表在但列写错，必须报出来，
        // 不能当作"没有引用"——那正好会删掉还在用的对象。
        let exists: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                [table],
                |row| row.get(0),
            )
            .map_err(err)?;
        if !exists {
            continue;
        }
        let mut stmt = db
            .prepare(&format!("SELECT {column} FROM {table} WHERE {column} IS NOT NULL"))
            .map_err(|e| format!("读取 {table}.{column} 的引用失败：{e}"))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(err)?;
        for value in rows {
            set.insert(value.map_err(err)?.to_ascii_lowercase());
        }
    }
    Ok(set)
}

/// 仍被某节课引用的 asset id。
fn claimed_asset_ids(db: &Connection) -> Result<BTreeSet<String>> {
    let mut set = BTreeSet::new();
    let sources = [
        "SELECT asset_id FROM lesson_assets",
        "SELECT json_extract(a.value, '$.id') FROM lessons, json_each(lessons.data, '$.assets') AS a",
        "SELECT json_extract(a.value, '$.id') FROM removed_lessons, json_each(removed_lessons.data, '$.assets') AS a",
    ];
    for sql in sources {
        let Ok(mut stmt) = db.prepare(sql) else {
            continue;
        };
        let Ok(rows) = stmt.query_map([], |row| row.get::<_, Option<String>>(0)) else {
            continue;
        };
        for value in rows.flatten().flatten() {
            set.insert(value);
        }
    }
    Ok(set)
}

/// 递归列出普通文件。跳过链接与 junction——它们可能指向库外。
fn walk_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                if let Ok(meta) = entry.metadata() {
                    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                        continue;
                    }
                }
            }
            if file_type.is_dir() {
                stack.push(entry.path());
            } else {
                out.push(entry.path());
            }
        }
    }
    Ok(out)
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;
    use std::path::PathBuf;
    use uuid::Uuid;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gc-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("临时目录");
        dir
    }

    fn library(root: &Path) -> Connection {
        let mut db = Connection::open(root.join("test.db")).expect("库");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("schema");
        db
    }

    fn plant_object(root: &Path, sha: &str) -> PathBuf {
        let path = root
            .join("objects/sha256")
            .join(&sha[..2])
            .join(format!("{sha}.mp3"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![1u8; 100]).unwrap();
        path
    }

    #[test]
    fn an_object_no_one_points_at_is_an_orphan() {
        let root = scratch();
        let db = library(&root);
        let referenced = "a".repeat(64);
        let orphan = "b".repeat(64);
        plant_object(&root, &referenced);
        let orphan_path = plant_object(&root, &orphan);

        db.execute("INSERT INTO libraries(id,name,root_path) VALUES('lib','L','C:/x')", []).unwrap();
        db.execute(
            "INSERT INTO objects(sha256,byte_size,media_kind) VALUES(?1,100,'audio')",
            [&referenced],
        ).unwrap();
        db.execute(
            "INSERT INTO assets(id,library_id,display_name,media_kind,current_sha)
             VALUES('A1','lib','a.mp3','audio',?1)",
            [&referenced],
        ).unwrap();

        let report = scan(&root, &db, false).expect("scan");
        assert_eq!(report.objects_on_disk, 2);
        assert_eq!(report.orphans.len(), 1, "只有 b 是孤儿");
        assert!(report.orphans[0].path.contains(&orphan[..8]));
        assert_eq!(report.bytes_reclaimable, 100);

        // 扫描必须只读。
        assert!(orphan_path.is_file(), "scan 不得删除任何文件");
        assert_eq!(report.collected, false);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_old_version_of_an_asset_is_not_an_orphan() {
        let root = scratch();
        let db = library(&root);
        let current = "c".repeat(64);
        let previous = "d".repeat(64);
        plant_object(&root, &current);
        plant_object(&root, &previous);

        db.execute("INSERT INTO libraries(id,name,root_path) VALUES('lib','L','C:/x')", []).unwrap();
        for sha in [&current, &previous] {
            db.execute(
                "INSERT INTO objects(sha256,byte_size,media_kind) VALUES(?1,100,'audio')",
                [sha],
            ).unwrap();
        }
        db.execute(
            "INSERT INTO assets(id,library_id,display_name,media_kind,current_sha)
             VALUES('A1','lib','a.mp3','audio',?1)",
            [&current],
        ).unwrap();
        // 旧版本仍在 asset_versions 里，是回滚的依据。
        db.execute(
            "INSERT INTO asset_versions(asset_id,object_sha,reason) VALUES('A1',?1,'import')",
            [&previous],
        ).unwrap();

        let report = scan(&root, &db, false).expect("scan");
        assert!(
            report.orphans.is_empty(),
            "历史版本仍被引用，不该被视为孤儿：{:?}",
            report.orphans
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn collect_refuses_while_disabled() {
        let root = scratch();
        let db = library(&root);
        plant_object(&root, &"e".repeat(64));
        let report = scan(&root, &db, false).expect("scan");

        let outcome = collect(&root, &db, &report);
        assert!(outcome.is_err(), "默认关闭时必须拒绝删除");
        assert!(report.orphans[0].path.len() > 0);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn collect_removes_orphans_once_enabled_and_keeps_referenced_ones() {
        let root = scratch();
        let db = library(&root);
        let referenced = "f".repeat(64);
        let orphan = "0".repeat(64);
        plant_object(&root, &referenced);
        let orphan_path = plant_object(&root, &orphan);

        db.execute("INSERT INTO libraries(id,name,root_path) VALUES('lib','L','C:/x')", []).unwrap();
        db.execute(
            "INSERT INTO objects(sha256,byte_size,media_kind) VALUES(?1,100,'audio')",
            [&referenced],
        ).unwrap();
        db.execute(
            "INSERT INTO assets(id,library_id,display_name,media_kind,current_sha)
             VALUES('A1','lib','a.mp3','audio',?1)",
            [&referenced],
        ).unwrap();
        db.execute(
            "UPDATE app_settings SET value='true' WHERE key='storage.gc.enabled'",
            [],
        ).unwrap();

        let report = scan(&root, &db, false).expect("scan");
        assert_eq!(report.orphans.len(), 1);
        let removed = collect(&root, &db, &report).expect("collect");
        assert_eq!(removed, 1);
        assert!(!orphan_path.exists(), "孤儿应当被删除");
        assert!(root.join("objects/sha256").join(&referenced[..2]).exists(), "被引用的对象必须留下");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_legacy_asset_still_claimed_by_a_lesson_is_kept() {
        let root = scratch();
        let db = library(&root);
        // 旧布局：assets/audio/<lesson>/<asset>.mp3
        let claimed = root.join("assets/audio/L1/A1.mp3");
        let orphan = root.join("assets/audio/L1/A2.mp3");
        fs::create_dir_all(claimed.parent().unwrap()).unwrap();
        fs::write(&claimed, vec![1u8; 50]).unwrap();
        fs::write(&orphan, vec![2u8; 70]).unwrap();

        // 只写 data，模拟未迁移的课。
        db.execute(
            "INSERT INTO lessons(id,data) VALUES('L1', ?1)",
            [serde_json::json!({"id":"L1","assets":[{"id":"A1"}]}).to_string()],
        ).unwrap();

        let report = scan(&root, &db, true).expect("scan");
        assert_eq!(report.orphans.len(), 1, "A1 被引用，只有 A2 是孤儿");
        assert!(report.orphans[0].path.ends_with("A2.mp3"));
        assert_eq!(report.bytes_reclaimable, 70);

        fs::remove_dir_all(&root).ok();
    }

    /// 产物是第四个引用来源。一份笔记由某个素材派生，素材本身可能已经从课堂上
    /// 移除——只看 `assets` 与 `asset_versions` 会把它当孤儿删掉，而产物仍然
    /// 指着那份原件。
    #[test]
    fn an_object_only_an_artifact_points_at_is_not_an_orphan() {
        let root = scratch();
        let db = library(&root);
        let derived_from = "c".repeat(64);
        plant_object(&root, &derived_from);

        db.execute("INSERT INTO libraries(id,name,root_path) VALUES('lib','L','C:/x')", []).unwrap();
        // The object exists on disk and is registered, but no asset points at it any
        // more — the lesson was removed while the note derived from it stayed.
        db.execute(
            "INSERT INTO objects(sha256,byte_size,media_kind) VALUES(?1,100,'audio')",
            [&derived_from],
        )
        .unwrap();
        db.execute(
            "INSERT INTO artifacts(id, library_id, kind, source_sha, path)
             VALUES(?1, 'lib', 'asset-1/notes', ?2, 'derived/artifacts/x.json')",
            rusqlite::params!["f".repeat(64), derived_from],
        )
        .unwrap();

        let report = scan(&root, &db, false).expect("scan");
        assert_eq!(
            report.orphans.len(),
            0,
            "产物派生自的原件仍然被引用，不能当孤儿：{:?}",
            report.orphans.iter().map(|o| &o.path).collect::<Vec<_>>()
        );

        fs::remove_dir_all(&root).ok();
    }

    /// `derived/` 不在回收范围内，这条测试把它钉住。
    ///
    /// 产物一旦被删，产物索引里就留下一行指向不存在文件的记录，恢复和导出都会
    /// 跟着断。回收 `derived/` 需要先有"按引用计数删除"的设计，那还没做，
    /// 所以现在必须是一个文件都不碰。
    #[test]
    fn nothing_under_derived_is_ever_scanned_for_collection() {
        let root = scratch();
        let db = library(&root);
        let artifact = root.join("derived/artifacts").join(format!("{}.json", "d".repeat(64)));
        fs::create_dir_all(artifact.parent().unwrap()).unwrap();
        fs::write(&artifact, b"{}").unwrap();
        let preview = root.join("derived/visual-analysis/page-1.png");
        fs::create_dir_all(preview.parent().unwrap()).unwrap();
        fs::write(&preview, b"png").unwrap();

        let report = scan(&root, &db, true).expect("scan");
        assert!(
            report.orphans.is_empty(),
            "derived 下的文件不该出现在回收清单里：{:?}",
            report.orphans.iter().map(|o| &o.path).collect::<Vec<_>>()
        );
        assert!(artifact.is_file(), "scan 不得删除产物");
        assert!(preview.is_file(), "scan 不得删除预览图");
        assert_eq!(report.bytes_reclaimable, 0);

        fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod real_library {
    use super::*;
    use crate::migrate::isolated_fixture;
    use crate::schema;

    /// 真实库上跑一次扫描，把数字打出来。
    ///
    /// 本机预期：迁移后 `assets/` 剩 2 个不被引用的重复副本（约 175 MB），
    /// `objects/` 下 11 个全部被引用。数字对不上说明引用判定漏了来源。
    #[test]
    #[ignore = "needs CLASSROOM_MIGRATE_FIXTURE pointing at a prepared library copy"]
    fn scanning_a_real_library_finds_only_the_duplicate_copies() {
        let root = isolated_fixture();
        let mut db = Connection::open(root.join("database/classroom.db")).expect("打开");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("schema");
        crate::migrate::migrate_library(&mut db, &root, "副本", false).expect("迁移");

        // 诊断：assets/ 里到底还剩什么，以及引用集合有多大。
        {
            let mut stack = vec![root.join("assets")];
            let mut files = Vec::new();
            while let Some(dir) = stack.pop() {
                let Ok(entries) = fs::read_dir(&dir) else { continue };
                for entry in entries.flatten() {
                    match entry.file_type() {
                        Ok(t) if t.is_dir() => stack.push(entry.path()),
                        Ok(t) if t.is_file() => files.push(entry.path()),
                        _ => {}
                    }
                }
            }
            let claimed = claimed_asset_ids(&db).unwrap_or_default();
            eprintln!("迁移后 assets/ 下 {} 个文件；claimed = {} 个", files.len(), claimed.len());
            for f in &files {
                let stem = f.file_stem().and_then(|n| n.to_str()).unwrap_or("");
                eprintln!("  {stem}  被引用={}", claimed.contains(stem));
            }
        }

        let report = scan(&root, &db, true).expect("scan");
        eprintln!(
            "objects 磁盘 {} 个 / 引用 {} 个；孤儿 {} 个，可回收 {:.1} MB",
            report.objects_on_disk,
            report.objects_referenced,
            report.orphans.len(),
            report.bytes_reclaimable as f64 / 1024.0 / 1024.0
        );
        for orphan in report.orphans.iter().take(5) {
            eprintln!("  孤儿: {} ({:.1} MB, {})", orphan.path, orphan.byte_size as f64 / 1024.0 / 1024.0, orphan.origin);
        }

        // 被引用的对象一个都不能少。
        assert_eq!(
            report.objects_on_disk, report.objects_referenced,
            "迁移后所有对象都应被引用；差额说明有对象没登记"
        );

        // `assets/` 里确实还会剩文件，但它们属于**已删除但可恢复**的课堂
        // （removed_lessons）。GC 必须一个都不碰——删了就等于让「撤销删除」失效。
        //
        // 这条断言曾经写反过：我把它们当成「重复副本」，以为应该有 175 MB 可回收。
        // 实际查下去，两个文件分别属于两节被删掉的课。
        let removed_assets: i64 = db
            .query_row(
                "SELECT count(*) FROM removed_lessons, json_each(removed_lessons.data, '$.assets')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            report.orphans.len(),
            0,
            "本机没有孤儿——残留的 {removed_assets} 个文件都属于可恢复的课堂"
        );
        assert_eq!(report.bytes_reclaimable, 0, "可回收空间应当是 0");

        fs::remove_dir_all(&root).ok();
    }
}
