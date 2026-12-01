//! 备份格式：全局快照 + 按 `library_id` 导出的子集。
//!
//! ADR 决策 2 的 Q23 定的是这个形态，而它依赖决策 1——没有全局数据库就没有「全局
//! 快照」可言。决策 1 落地之后，这里才有东西可做。
//!
//! # 一个备份包含什么
//!
//! ```text
//! 备份包/
//! ├── manifest.json      描述：来源、库 id、文件清单、模型清单
//! ├── database/
//! │   ├── global.db      全局快照（所有库的元数据）
//! │   └── library.db     该库的子集（可直接还原成一个能用的库）
//! └── objects/           该库引用的对象文件
//! ```
//!
//! # 为什么两个数据库
//!
//! `global.db` 让恢复之后还能知道「这个库当时在整体里是什么位置」——它的
//! `library_id`、`root_path`、还有同机器上其它库的存在。`library.db` 是**能独立
//! 还原**的那一份：把它换成 `classroom.db` 就直接是一个可用的单库。
//!
//! 只留 global 的话，恢复要先把全局库还原再筛出子集，多一步且容易错；只留 library
//! 的话，库与库之间的关系丢了。
//!
//! # 子集导出的顺序
//!
//! 必须按外键依赖的顺序插入，否则 `foreign_keys = ON` 时会拒绝。顺序写在
//! `SUBSET_TABLES` 里，注释标了每张表按什么过滤。

use super::{err, Result};
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

/// 子集里要带上的表，按外键依赖排序。
///
/// 每张表后面是过滤条件；`?1` 始终是 `library_id`。
const SUBSET_TABLES: &[(&str, &str)] = &[
    // 库本身。
    ("libraries", "id = ?1"),
    // 课程与课堂。
    ("courses", "library_id = ?1"),
    ("lessons", "library_id = ?1"),
    ("removed_lessons", "library_id = ?1"),
    // 对象与资料。`objects` 没有 library_id，靠被引用的 asset 反查。
    (
        "objects",
        "sha256 IN (
             SELECT current_sha FROM assets WHERE library_id = ?1
             UNION SELECT object_sha FROM asset_versions
                   WHERE asset_id IN (SELECT id FROM assets WHERE library_id = ?1)
         )",
    ),
    ("assets", "library_id = ?1"),
    (
        "asset_versions",
        "asset_id IN (SELECT id FROM assets WHERE library_id = ?1)",
    ),
    (
        "lesson_assets",
        "lesson_id IN (SELECT id FROM lessons WHERE library_id = ?1)",
    ),
    // 笔记。
    (
        "note_revisions",
        "lesson_id IN (SELECT id FROM lessons WHERE library_id = ?1)",
    ),
    (
        "notes",
        "revision_id IN (
             SELECT id FROM note_revisions
             WHERE lesson_id IN (SELECT id FROM lessons WHERE library_id = ?1)
         )",
    ),
    // 转录与说话人。
    (
        "transcript_revisions",
        "lesson_id IN (SELECT id FROM lessons WHERE library_id = ?1)",
    ),
    (
        "transcript_segments",
        "revision_id IN (
             SELECT id FROM transcript_revisions
             WHERE lesson_id IN (SELECT id FROM lessons WHERE library_id = ?1)
         )",
    ),
    (
        "speaker_segments",
        "revision_id IN (
             SELECT id FROM transcript_revisions
             WHERE lesson_id IN (SELECT id FROM lessons WHERE library_id = ?1)
         )",
    ),
    // 总览、整块结果、运行记录。
    (
        "lesson_summaries",
        "lesson_id IN (SELECT id FROM lessons WHERE library_id = ?1)",
    ),
    (
        "stage_results",
        "lesson_id IN (SELECT id FROM lessons WHERE library_id = ?1)",
    ),
    (
        "stage_attempts",
        "lesson_id IN (SELECT id FROM lessons WHERE library_id = ?1)",
    ),
    // Artifact 引用。
    (
        "artifact_refs",
        "lesson_id IN (SELECT id FROM lessons WHERE library_id = ?1)",
    ),
    (
        "artifacts",
        "id IN (
             SELECT artifact_id FROM artifact_refs
             WHERE lesson_id IN (SELECT id FROM lessons WHERE library_id = ?1)
         )",
    ),
];

/// 导出结果，供 manifest 与报告使用。
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct SubsetReport {
    pub library_id: String,
    pub tables: Vec<(String, usize)>,
    pub total_rows: usize,
}

/// 把某个库的全部数据导出成一个独立的、可还原的 SQLite 文件。
///
/// `destination` 是目标文件路径（目录须已存在）。写入过程用 `.partial` 再改名，
/// 中途失败不会留下半成品。
pub fn export_library_subset(
    source: &Connection,
    library_id: &str,
    destination: &Path,
) -> Result<SubsetReport> {
    if !source.is_autocommit() {
        return Err("导出子集前请先结束当前事务".into());
    }

    let partial = destination.with_extension("db.partial");
    let _ = std::fs::remove_file(&partial);

    let result = (|| -> Result<SubsetReport> {
        {
            let target = Connection::open(&partial).map_err(err)?;
            copy_schema(source, &target)?;
            target
                .pragma_update(None, "foreign_keys", false)
                .map_err(err)?;
        }

        // 复制数据用 ATTACH：让 SQLite 自己在两个库之间搬行，比在 Rust 里逐行读再写快得多。
        source
            .execute(
                "ATTACH DATABASE ?1 AS subset",
                [partial.to_string_lossy().to_string()],
            )
            .map_err(err)?;

        let mut report = SubsetReport {
            library_id: library_id.to_owned(),
            ..Default::default()
        };

        let mut outcome = Ok(());
        for (table, filter) in SUBSET_TABLES {
            let sql = format!(
                "INSERT INTO subset.{table} SELECT * FROM main.{table} WHERE {filter}"
            );
            match source.execute(&sql, [library_id]) {
                Ok(rows) => {
                    report.total_rows += rows;
                    report.tables.push(((*table).to_owned(), rows));
                }
                Err(error) => {
                    // 表可能不存在（未迁移的库），跳过而不是整体失败。
                    if is_missing_table(&error) {
                        continue;
                    }
                    outcome = Err(format!("导出 {table} 失败：{error}"));
                    break;
                }
            }
        }

        // `objects` 的复制可能因为同一 sha 被多库共享而重复插入，用 OR IGNORE 已经
        // 在 schema 里保证主键冲突安全；这里不再补救。

        let _ = source.execute_batch("DETACH DATABASE subset");
        outcome?;
        Ok(report)
    })();

    match result {
        Ok(report) => {
            std::fs::rename(&partial, destination).map_err(err)?;
            Ok(report)
        }
        Err(error) => {
            let _ = std::fs::remove_file(&partial);
            Err(error)
        }
    }
}

/// 把源库的 schema 复制到目标库。
///
/// 只搬 `CREATE TABLE` / `INDEX` / `TRIGGER` / 虚拟表与它们的影子表，不搬数据。
/// 直接执行 `sqlite_master.sql` 是最省事也最准确的做法——手写一遍等于把
/// `schema_v5.rs` 再抄一份，两份迟早会不一样。
fn copy_schema(source: &Connection, target: &Connection) -> Result<()> {
    let mut stmt = source
        .prepare(
            "SELECT sql FROM sqlite_master
             WHERE sql IS NOT NULL
               AND type IN ('table', 'index', 'trigger')
               AND name NOT LIKE 'sqlite_%'
             ORDER BY
               CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1 ELSE 2 END,
               rowid",
        )
        .map_err(err)?;
    let statements = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;

    for sql in statements {
        // 虚拟表（FTS5）的影子表在源库里以普通表出现，会重复创建；
        // 失败就跳过——它们的行会随主表一起被重建触发器补上。
        let _ = target.execute_batch(&sql);
    }
    Ok(())
}

fn is_missing_table(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(_, Some(message)) if message.contains("no such table")
    )
}

/// 打开一个已导出的子集，用于恢复。
pub fn open_subset(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
    db.pragma_update(None, "foreign_keys", true).map_err(err)?;
    Ok(db)
}

/// 子集里有多少节课。恢复前的完整性检查用。
pub fn subset_lesson_count(path: &Path) -> Result<i64> {
    let db = open_subset(path)?;
    db.query_row("SELECT count(*) FROM lessons", [], |row| row.get(0))
        .map_err(err)
}

/// 子集是否自洽：外键与完整性检查都过。
pub fn subset_is_sound(path: &Path) -> Result<bool> {
    let db = open_subset(path)?;
    let integrity: String = db
        .pragma_query_value(None, "integrity_check", |row| row.get(0))
        .map_err(err)?;
    if integrity != "ok" {
        return Ok(false);
    }
    let mut stmt = db.prepare("PRAGMA foreign_key_check").map_err(err)?;
    let violations = stmt
        .query_map([], |_| Ok(()))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    Ok(violations.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;
    use std::fs;
    use uuid::Uuid;

    fn scratch() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("subset-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("临时目录");
        dir
    }

    /// 造一个有内容的库：1 个 library、2 节课、各自的笔记与转录。
    fn seeded(root: &std::path::Path) -> (Connection, String) {
        // 库根必须真实存在：迁移要把它登记进 `libraries`。
        let library_root = root.join("library");
        fs::create_dir_all(&library_root).unwrap();

        let mut db = Connection::open(root.join("global.db")).unwrap();
        schema::configure(&db).unwrap();
        schema::migrate_library_schema(&mut db, None).unwrap();
        // `courses` 的重建发生在**数据迁移**里，不是 Schema 迁移。跳过这一步，
        // `courses` 还是 v1 的一列结构，插 `id` 会报 "no column named id"。
        crate::migrate::migrate_library(&mut db, &library_root, "测试库", false).unwrap();

        // 用**迁移建的**那个 library，不要手插：迁移按真实 `root_path` 查/建，
        // 手插一个 `C:/lib` 只会得到第二行，导出时会选错 id。
        let lib: String = db
            .query_row("SELECT id FROM libraries LIMIT 1", [], |r| r.get(0))
            .unwrap();
        db.execute(
            "INSERT INTO courses(id,library_id,name) VALUES('c',?1,'Calc')",
            [&lib],
        )
        .unwrap();
        // 笔记与转录都引用 `assets(id)`，外键开着时缺了它插不进去。
        let sha = "a".repeat(64);
        db.execute(
            "INSERT INTO objects(sha256,byte_size,media_kind) VALUES(?1,100,'audio')",
            [&sha],
        )
        .unwrap();
        db.execute(
            "INSERT INTO assets(id,library_id,display_name,media_kind,current_sha)
             VALUES('A1',?1,'a.mp3','audio',?2)",
            rusqlite::params![&lib, &sha],
        )
        .unwrap();

        for id in ["L1", "L2"] {
            // `lessons.data` 是 v1 就有的 NOT NULL 列，新版仍用它存原始 JSON。
            db.execute(
                "INSERT INTO lessons(id, data, library_id, course_id, title, legacy_json)
                 VALUES(?1, '{}', ?2, 'c', 'T', '{}')",
                rusqlite::params![id, &lib],
            )
            .unwrap();
            db.execute(
                "INSERT INTO note_revisions(lesson_id, asset_id, origin) VALUES(?1, 'A1', 'ai')",
                [id],
            )
            .unwrap();
            let rev = db.last_insert_rowid();
            db.execute(
                "INSERT INTO notes(revision_id, ordinal, kind, text) VALUES(?1, 0, 'k', 'n')",
                [rev],
            )
            .unwrap();
            db.execute(
                "INSERT INTO transcript_revisions(lesson_id, asset_id) VALUES(?1, 'A1')",
                [id],
            )
            .unwrap();
            let trev = db.last_insert_rowid();
            db.execute(
                "INSERT INTO transcript_segments(revision_id, ordinal, start_ms, end_ms, text)
                 VALUES(?1, 0, 0, 1000, 'hi')",
                [trev],
            )
            .unwrap();
        }
        (db, lib)
    }

    #[test]
    fn a_subset_carries_every_table_that_belongs_to_the_library() {
        let root = scratch();
        let (db, lib) = seeded(&root);
        let target = root.join("library.db");

        let report = export_library_subset(&db, &lib, &target).expect("导出");
        assert_eq!(report.library_id, lib);
        assert!(report.total_rows > 0, "应当导出行");

        let tables: Vec<&str> = report.tables.iter().map(|(t, _)| t.as_str()).collect();
        for expected in ["libraries", "lessons", "note_revisions", "notes", "transcript_segments"] {
            assert!(tables.contains(&expected), "子集应当包含 {expected}");
        }

        // 导出的文件本身要是自洽的。
        assert!(subset_is_sound(&target).expect("检查"), "子集应当通过完整性检查");
        assert_eq!(subset_lesson_count(&target).expect("计数"), 2);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn exporting_one_library_does_not_drag_in_another() {
        let root = scratch();
        let (db, _) = seeded(&root);
        // 第二个库，各自一节课。
        db.execute("INSERT INTO libraries(id,name,root_path) VALUES('lib2','M','C:/m')", [])
            .unwrap();
        db.execute(
            "INSERT INTO lessons(id, data, library_id, title) VALUES('L9','{}','lib2','other')",
            [],
        )
        .unwrap();

        let target = root.join("lib2.db");
        export_library_subset(&db, "lib2", &target).expect("导出");

        assert_eq!(subset_lesson_count(&target).expect("计数"), 1, "只应有 lib2 的一节课");
        let extracted = open_subset(&target).unwrap();
        let title: String = extracted
            .query_row("SELECT title FROM lessons", [], |r| r.get(0))
            .unwrap();
        assert_eq!(title, "other");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_failed_export_leaves_no_partial_file() {
        let root = scratch();
        let (db, _) = seeded(&root);
        let target = root.join("blocked");
        // 目标目录不存在 → 应当失败，且不留 .partial。
        let outcome = export_library_subset(&db, "lib", &target.join("x.db"));
        assert!(outcome.is_err(), "父目录不存在时应当失败");
        assert!(!target.join("x.db.partial").exists());

        fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod real_library {
    use super::*;
    use crate::migrate::{isolated_fixture, migrate_library};
    use crate::schema;

    /// 真实库上导一次子集，把数字打出来并验证自洽。
    #[test]
    #[ignore = "needs CLASSROOM_MIGRATE_FIXTURE pointing at a prepared library copy"]
    fn a_real_library_exports_a_sound_subset() {
        let root = isolated_fixture();
        // 副本里的数据库在 `<库根>/database/classroom.db`——不是新建一个
        // `global.db`。第一次写这个测试时我开了个空文件，于是子集只有 libraries
        // 一行，而断言 `lessons == originals` 两边都是 0，竟然"通过"了。
        let source_db = root.join("database/classroom.db");
        let mut db = Connection::open(&source_db).expect("打开副本数据库");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("schema");
        migrate_library(&mut db, &root, "副本", false).expect("迁移");

        let lib: String = db
            .query_row("SELECT id FROM libraries LIMIT 1", [], |r| r.get(0))
            .expect("library");

        let target = root.join("subset.db");
        let report = export_library_subset(&db, &lib, &target).expect("导出");

        eprintln!("子集：{} 张表，{} 行", report.tables.len(), report.total_rows);
        for (table, rows) in &report.tables {
            if *rows > 0 {
                eprintln!("  {table:26} {rows:6}");
            }
        }

        assert!(report.total_rows > 0, "应当导出行");
        assert!(subset_is_sound(&target).expect("检查"), "子集必须通过完整性检查");

        let lessons = subset_lesson_count(&target).expect("计数");
        let originals: i64 = db
            .query_row("SELECT count(*) FROM lessons", [], |r| r.get(0))
            .unwrap();
        assert_eq!(lessons, originals, "子集里的课堂数应与源库一致");

        // 笔记与转录都要带上——只搬表结构不搬数据是这类导出最容易犯的错。
        let notes: i64 = open_subset(&target)
            .unwrap()
            .query_row("SELECT count(*) FROM notes", [], |r| r.get(0))
            .unwrap();
        let source_notes: i64 = db
            .query_row("SELECT count(*) FROM notes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(notes, source_notes, "笔记数应一致");

        std::fs::remove_dir_all(&root).ok();
    }
}
