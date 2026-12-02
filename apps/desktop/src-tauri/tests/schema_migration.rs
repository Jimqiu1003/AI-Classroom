use classroom_storage::{load, migrate_library_schema, save};
use rusqlite::Connection;
use serde_json::Value;
use std::{fs, path::PathBuf};
use uuid::Uuid;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("classroom-schema-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn version(db: &Connection) -> u32 {
    db.pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}
fn legacy() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL);")
        .unwrap();
    db
}

#[test]
fn migrates_once_and_retains_a_readable_pre_migration_snapshot() {
    let scratch = Scratch::new();
    let mut db = legacy();
    let fixture: Value = serde_json::from_str(include_str!("fixtures/lab-1.0.0.json")).unwrap();
    let id = fixture["id"].as_str().unwrap();
    save(&db, &fixture).unwrap();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    assert_eq!(version(&db), classroom_storage::SCHEMA_VERSION);
    assert_eq!(load(&db, id).unwrap(), fixture);
    let course: String = db
        .query_row("SELECT name FROM courses", [], |row| row.get(0))
        .unwrap();
    assert_eq!(course, fixture["course"].as_str().unwrap());

    let mut snapshots = fs::read_dir(&scratch.0).unwrap();
    let oldest = snapshots
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("classroom.db");
    assert!(snapshots.next().is_none());
    let snapshot = Connection::open(oldest).unwrap();
    assert_eq!(version(&snapshot), 0);
    assert_eq!(load(&snapshot, id).unwrap(), fixture);
}

#[test]
fn rejects_future_schema_without_changes() {
    let scratch = Scratch::new();
    let mut db = legacy();
    // One past the schema this build writes: a library from a newer release.
    // Derived, not a literal: a literal here silently stops being "one past" the
    // moment the schema is bumped, and this test passed for the wrong reason once.
    db.pragma_update(None, "user_version", classroom_storage::SCHEMA_VERSION + 1)
        .unwrap();
    assert!(migrate_library_schema(&mut db, Some(&scratch.0)).is_err());
    assert_eq!(
        version(&db),
        classroom_storage::SCHEMA_VERSION + 1,
        "a refused migration must leave the version alone"
    );
    assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 0);
}

#[test]
fn failed_backfill_rolls_back_schema_and_leaves_recovery_copy() {
    let scratch = Scratch::new();
    let mut db = legacy();
    db.execute("INSERT INTO lessons VALUES ('legacy', 'invalid JSON')", [])
        .unwrap();
    assert!(migrate_library_schema(&mut db, Some(&scratch.0)).is_err());
    assert_eq!(version(&db), 0);
    let tables: i64 = db
        .query_row("SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name IN ('courses', 'jobs')", [], |row| row.get(0))
        .unwrap();
    assert_eq!(tables, 0);
    assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 1);
}

#[test]
fn failure_to_create_a_snapshot_prevents_any_migration_writes() {
    let scratch = Scratch::new();
    let not_a_directory = scratch.0.join("file");
    fs::write(&not_a_directory, b"existing").unwrap();
    let mut db = legacy();
    assert!(migrate_library_schema(&mut db, Some(&not_a_directory)).is_err());
    assert_eq!(version(&db), 0);
    let tables: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name='courses'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0);
    assert_eq!(fs::read(not_a_directory).unwrap(), b"existing");
}

/// 用**真实课堂库的副本**验证 8 → 当前版本的升级。
///
/// 默认跳过：它读一个外部文件，仓库里不该有用户数据。手动运行：
///   `$env:CLASSROOM_V8_FIXTURE="<副本路径>"; cargo test --test schema_migration -- --ignored v8`
///
/// 副本必须用 SQLite 的 backup API 生成（`VACUUM INTO` 或 `.backup`），不能直接
/// 复制 `.db`——`-wal` 里没 checkpoint 的事务会丢。
///
/// 这条测试回答的是 issue #17 指出的那个缺口：CI 里的库永远是空的，所以
/// 「升级会不会把真实数据弄丢」从来没被真正验证过。
#[test]
#[ignore = "needs CLASSROOM_V8_FIXTURE pointing at a backup-API copy of a real v8 library"]
fn a_real_v8_library_upgrades_to_the_current_schema_without_losing_a_row() {
    let path = std::env::var("CLASSROOM_V8_FIXTURE")
        .expect("CLASSROOM_V8_FIXTURE 应指向一个真实 v8 库的副本");

    // 改的是副本：fixture 是只读输入。
    let scratch = Scratch::new();
    let working = scratch.0.join("v8.db");
    fs::copy(&path, &working).expect("复制 fixture 到工作目录");
    let mut db = Connection::open(&working).expect("打开工作副本");

    assert_eq!(version(&db), 8, "fixture 应当是 v8");

    const TABLES: [&str; 7] = [
        "lessons",
        "notes",
        "transcript_segments",
        "speaker_segments",
        "cloud_requests",
        "stage_attempts",
        "courses",
    ];
    let counts = |db: &Connection| -> Vec<i64> {
        TABLES
            .iter()
            .map(|table| {
                db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0))
                    .unwrap()
            })
            .collect()
    };
    let before = counts(&db);
    let lessons_before: Vec<(String, String)> = db
        .prepare("SELECT id, data FROM lessons ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();

    migrate_library_schema(&mut db, Some(&scratch.0)).expect("升级到当前版本");

    assert_eq!(version(&db), classroom_storage::SCHEMA_VERSION);
    assert_eq!(
        counts(&db),
        before,
        "升级不得增删任何行：{} -> 当前",
        TABLES.join("/")
    );
    let lessons_after: Vec<(String, String)> = db
        .prepare("SELECT id, data FROM lessons ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(lessons_before, lessons_after, "升级不得改动任何一节课的 JSON");

    // 新列存在，而且历史行是 NULL —— 不编造归属。
    let columns: Vec<String> = db
        .prepare("SELECT name FROM pragma_table_info('cloud_requests')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(columns.contains(&"lesson_id".to_owned()));
    assert!(columns.contains(&"asset_id".to_owned()));
    let unowned: i64 = db
        .query_row(
            "SELECT count(*) FROM cloud_requests WHERE lesson_id IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let total: i64 = db
        .query_row("SELECT count(*) FROM cloud_requests", [], |row| row.get(0))
        .unwrap();
    assert_eq!(unowned, total, "历史账本行的课堂归属当时就没记，只能是 NULL");

    let integrity: String = db
        .pragma_query_value(None, "integrity_check", |row| row.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let violations: i64 = db
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .query_map([], |_| Ok(()))
        .unwrap()
        .count() as i64;
    assert_eq!(violations, 0, "升级后不得留下外键违规");

    // Schema 10: the index must now answer Chinese. Before the rebuild these
    // queries returned nothing at all, which is the defect behind issue #18.
    let tokenizer: String = db
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name='notes_fts'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(tokenizer.contains("trigram"), "索引必须用能切中文的分词器");

    // Take a real four-character fragment out of real content, so the query is
    // known to be present. A made-up word would prove nothing.
    let fragment: String = db
        .query_row(
            "SELECT substr(text, 1, 4) FROM notes WHERE length(text) >= 4 LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let indexed: i64 = db
        .query_row(
            "SELECT count(*) FROM notes_fts WHERE notes_fts MATCH ?1",
            [format!("\"{fragment}\"")],
            |row| row.get(0),
        )
        .unwrap();
    let present: i64 = db
        .query_row(
            "SELECT count(*) FROM notes WHERE text LIKE ?1",
            [format!("%{fragment}%")],
            |row| row.get(0),
        )
        .unwrap();
    assert!(present > 0);
    assert_eq!(
        indexed, present,
        "索引与真实内容不符：内容里有 {present} 条含「{fragment}」，索引答出 {indexed} 条"
    );

    // Two characters is below the trigram width, so the search layer scans — and
    // the scan must find what a scan finds.
    let teacher: i64 = db
        .query_row(
            "SELECT count(*) FROM notes WHERE text LIKE '%老师%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let two = classroom_storage::search(&db, "老师", 200).unwrap();
    assert_eq!(two.strategy, classroom_storage::Strategy::Substring);
    assert_eq!(two.hits.len() as i64, teacher);
    assert!(teacher > 0, "fixture 里应当有含「老师」的笔记");

    let three = classroom_storage::search(&db, &fragment, 200).unwrap();
    assert_eq!(
        three.strategy,
        classroom_storage::Strategy::Index,
        "四字查询应当走索引"
    );
}
