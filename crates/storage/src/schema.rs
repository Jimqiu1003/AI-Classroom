use super::{create_database_snapshot, err, Result};
use rusqlite::{Connection, TransactionBehavior};
use std::{fs, path::Path};
use uuid::Uuid;

/// 库结构版本。每次改表必须 +1，且每步迁移独立分支。
///
/// 5：存储架构 2.1 的 28 张表（只建表，不迁数据）。见 `schema_v5.rs`。
/// 6：补上 Phase 10 比对暴露的缺口——`edits` / `history` / `llm_route` /
///    `summary_*` / `archived_at` 的列，`lesson_assets.ordinal`，以及
///    `stage_attempts` 缺的三个字段。见 `schema_v6.rs`。
/// 7：`removed_lessons.library_id`。同时把 `jobs` 与 `artifacts` 的**不改**理由
///    写进代码，避免"没做"和"决定不做"混为一谈。见 `schema_v7.rs`。
pub const SCHEMA_VERSION: u32 = 7;
const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS courses(name TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS jobs(lesson TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS cloud_requests(
        sent_at TEXT DEFAULT CURRENT_TIMESTAMP, model TEXT, usage TEXT,
        text_chars INTEGER, images INTEGER
    );
    INSERT OR IGNORE INTO courses(name)
        SELECT DISTINCT json_extract(data,'$.course') FROM lessons;
    CREATE TRIGGER IF NOT EXISTS lesson_course AFTER INSERT ON lessons BEGIN
        INSERT OR IGNORE INTO courses VALUES(json_extract(NEW.data,'$.course'));
    END;
";

const SOURCE_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS source_imports(
        batch TEXT NOT NULL, lesson TEXT NOT NULL, asset TEXT PRIMARY KEY, extension TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS removed_lessons(
        id TEXT PRIMARY KEY, data TEXT NOT NULL, removed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
    );
";

/// v4: one row per physical cloud execution. The bootstrap `SCHEMA` above keeps
/// the five-column table on purpose — a fresh library and a migrated one must
/// both reach the same fifteen columns through this same patch, or the two would
/// disagree on column order.
///
/// SQLite refuses a non-constant `ADD COLUMN` default, so every new column is
/// either nullable or constant. `state` defaults to `succeeded` because v4 sent
/// no row before the provider had already answered.
const CLOUD_ATTEMPT_SCHEMA: &str = "
    ALTER TABLE cloud_requests ADD COLUMN attempt_id TEXT;
    ALTER TABLE cloud_requests ADD COLUMN retry_of TEXT;
    ALTER TABLE cloud_requests ADD COLUMN attempt_no INTEGER NOT NULL DEFAULT 1;
    ALTER TABLE cloud_requests ADD COLUMN state TEXT NOT NULL DEFAULT 'succeeded';
    ALTER TABLE cloud_requests ADD COLUMN stage TEXT NOT NULL DEFAULT 'tutor';
    ALTER TABLE cloud_requests ADD COLUMN provider TEXT;
    ALTER TABLE cloud_requests ADD COLUMN request_fingerprint TEXT;
    ALTER TABLE cloud_requests ADD COLUMN error_class TEXT;
    ALTER TABLE cloud_requests ADD COLUMN error_http INTEGER;
    ALTER TABLE cloud_requests ADD COLUMN finished_at TEXT;
    CREATE UNIQUE INDEX IF NOT EXISTS cloud_attempt_id
        ON cloud_requests(attempt_id) WHERE attempt_id IS NOT NULL;
    CREATE INDEX IF NOT EXISTS cloud_attempt_open
        ON cloud_requests(state, sent_at);
";

const QUEUE_SCHEMA: &str = "
    -- `jobs` 是 v1 的表，Schema 5 决定保留它的一列形状（见 schema_v7.rs 的
    -- DEFERRED_TABLES）。这里用 IF NOT EXISTS 建一份兼容形状，因为下面那个触发器
    -- 引用它的 `lesson` 列——库只建了部分 v1 表时（测试库、任何精简库），缺了这句
    -- 迁移会直接失败在 `no such table: main.jobs`。真实库上它是空操作。
    CREATE TABLE IF NOT EXISTS jobs(lesson TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS job_queue_order(
        lesson TEXT PRIMARY KEY, priority INTEGER NOT NULL CHECK(priority BETWEEN 0 AND 3),
        queued_at INTEGER NOT NULL DEFAULT (unixepoch())
    );
    CREATE TRIGGER IF NOT EXISTS forget_job_queue_order AFTER DELETE ON jobs BEGIN
        DELETE FROM job_queue_order WHERE lesson=OLD.lesson;
    END;
";

/// 连接建立后、任何读写之前必须调用的 pragma 基线。
///
/// 每一条都对应一个真实的缺失，不是习惯性配置：
/// - `foreign_keys`：SQLite 默认 **OFF**，不开则 2.1 的外键全部形同虚设。
/// - `busy_timeout`：默认 0，第二个写者会**立即**失败而不是等待；桌面应用有后台
///   任务，必须等。
/// - `synchronous`：WAL 下默认 FULL，每次提交都 fsync；NORMAL 在 WAL 下足够安全。
/// - `journal_mode`：WAL 让读写并行。
pub fn configure(db: &Connection) -> Result<()> {
    db.pragma_update(None, "journal_mode", "WAL").map_err(err)?;
    db.pragma_update(None, "foreign_keys", true).map_err(err)?;
    db.pragma_update(None, "busy_timeout", 5000i64).map_err(err)?;
    db.pragma_update(None, "synchronous", "NORMAL").map_err(err)?;
    Ok(())
}

/// 逐个补齐缺失的列。已存在的跳过，所以整个迁移可以重跑。
///
/// 表**完全不存在**时直接返回：建表是 `CREATE TABLE IF NOT EXISTS` 的职责，不是这里。
/// 不加这个判断，`PRAGMA table_info` 对缺失的表返回空列表，于是每个列都会走到
/// `ALTER TABLE <缺表> ADD COLUMN` 并失败在 `no such table`。真实库里这些表都在
/// （v1 就建了），但任何只建了部分 v1 表的库——测试库、修复过的库——都会卡在这里。
fn add_missing_columns(tx: &Connection, table: &str, columns: &[(&str, &str)]) -> Result<()> {
    let mut stmt = tx
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(err)?;
    let existing: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    drop(stmt);

    if existing.is_empty() {
        return Ok(());
    }

    for (name, kind) in columns {
        if existing.iter().any(|column| column == name) {
            continue;
        }
        tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {name} {kind}"))
            .map_err(err)?;
    }
    Ok(())
}

/// Apply the supported schema transactionally. Existing version-zero libraries
/// get an independent database snapshot before any migration writes.
pub fn migrate_library_schema(
    db: &mut Connection,
    existing_backup_directory: Option<&Path>,
) -> Result<()> {
    let version: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(err)?;
    match version {
        SCHEMA_VERSION => return Ok(()),
        0..=4 => {}
        5 => {}
        6 => {}
        newer => return Err(format!("此课堂库的版本为 {newer}，请用支持它的应用打开")),
    }

    if let Some(directory) = existing_backup_directory {
        fs::create_dir_all(directory).map_err(err)?;
        create_database_snapshot(
            db,
            &directory.join(format!("schema-{version}-{}", Uuid::new_v4())),
        )?;
    }

    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let current: u32 = tx
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(err)?;
    if current == SCHEMA_VERSION {
        // Another writer finished first. Nothing was written in this
        // transaction, so end it explicitly instead of dropping a live
        // transaction on the way out of the function.
        tx.commit().map_err(err)?;
        return Ok(());
    }
    if current != version {
        return Err(format!("迁移期间课堂库版本已变为 {current}"));
    }
    if version == 0 {
        tx.execute_batch(SCHEMA).map_err(err)?;
    }
    if version < 2 {
        tx.execute_batch(SOURCE_SCHEMA).map_err(err)?;
    }
    tx.execute_batch(QUEUE_SCHEMA).map_err(err)?;
    if version < 4 {
        tx.execute_batch(CLOUD_ATTEMPT_SCHEMA).map_err(err)?;
    }
    if version < 5 {
        // 只建表，不填数据。旧表与 lesson JSON 一律不动，
        // 2.0 的读取路径在本版仍然有效。
        tx.execute_batch(super::schema_v5::SCHEMA_V5).map_err(err)?;
    }
    if version < 6 {
        // `ALTER TABLE ADD COLUMN` 没有 IF NOT EXISTS，只能先查再改。
        // 这一步只加空列，不填数据——填数据是 `migrate_library` 的事。
        //
        // `lessons` 的完整列在 `schema_v5` 的建表语句里，但那张表在 v4 已存在，
        // 所以建表被跳过（见 `schema_v5.rs` 顶部）。这里补上，让**只跑 Schema 迁移**
        // 的库也有完整结构，而不必等数据迁移。
        add_missing_columns(&tx, "lessons", super::migrate::LESSON_COLUMNS)?;
        add_missing_columns(&tx, "lessons", super::schema_v6::LESSON_COLUMNS_V6)?;
        add_missing_columns(
            &tx,
            super::schema_v6::ORDINAL_TABLE,
            super::schema_v6::LESSON_ASSET_COLUMNS_V6,
        )?;
        add_missing_columns(
            &tx,
            "stage_attempts",
            super::schema_v6::STAGE_ATTEMPT_COLUMNS_V6,
        )?;
    }
    if version < 7 {
        add_missing_columns(
            &tx,
            "removed_lessons",
            super::schema_v7::REMOVED_LESSON_COLUMNS_V7,
        )?;
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)
        .map_err(err)?;
    tx.commit().map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    /// 一个 2.1 的空库：pragma 已生效，表已建好。
    fn fresh() -> Connection {
        let mut db = Connection::open_in_memory().expect("open memory db");
        configure(&db).expect("configure");
        migrate_library_schema(&mut db, None).expect("migrate");
        db
    }

    fn table_count(db: &Connection) -> i64 {
        db.query_row(
            "SELECT count(*) FROM sqlite_master
             WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
            |row| row.get(0),
        )
        .expect("count tables")
    }

    fn pragma_int(db: &Connection, name: &str) -> i64 {
        db.pragma_query_value(None, name, |row| row.get(0))
            .unwrap_or_else(|e| panic!("read pragma {name}: {e}"))
    }

    #[test]
    fn a_fresh_library_reaches_schema_5() {
        let db = fresh();
        let version: u32 = db
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("user_version");
        assert_eq!(version, 7);
    }

    #[test]
    fn the_2_1_tables_exist() {
        let db = fresh();
        // 28 张业务表 + 2 张 FTS5 虚拟表 + 它们的影子表。
        // 这里只断言业务表，影子表数量随 SQLite 版本浮动。
        // 注意：lessons / courses / jobs / removed_lessons 不在列表里——
        // 它们在 v4 已存在且结构不同，留给迁移阶段（见 schema_v5.rs 顶部说明）。
        for name in [
            "libraries", "schema_migrations", "app_settings",
            "objects", "object_locations", "assets", "asset_versions", "lesson_assets",
            "note_revisions", "notes", "lesson_summaries",
            "transcript_revisions", "transcript_segments", "speaker_segments", "stage_results",
            "artifacts", "artifact_refs",
            "stage_attempts", "storage_operations",
            "model_catalog", "model_installations", "model_usage_refs",
            "backup_sets", "backup_objects",
        ] {
            let exists: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                    [name],
                    |row| row.get(0),
                )
                .expect("query sqlite_master");
            assert!(exists, "缺少表 {name}");
        }
        assert!(table_count(&db) >= 25);
    }

    #[test]
    fn configure_enables_foreign_keys_and_waits_for_locks() {
        let db = fresh();
        // SQLite 默认 foreign_keys = 0。不显式开启，2.1 的外键全是装饰。
        assert_eq!(pragma_int(&db, "foreign_keys"), 1);
        // 默认 busy_timeout = 0，第二个写者会立即失败而不是等待。
        assert_eq!(pragma_int(&db, "busy_timeout"), 5000);
        // synchronous: 0=OFF, 1=NORMAL, 2=FULL, 3=EXTRA
        assert_eq!(pragma_int(&db, "synchronous"), 1);
    }

    #[test]
    fn an_asset_cannot_reference_a_library_that_does_not_exist() {
        // 用 assets 而非 lessons：lessons 在 v4 已存在（只有 id/data 两列），
        // 本轮不建新结构，无法用它验证 library_id 外键。
        let db = fresh();
        let rejected = db.execute(
            "INSERT INTO assets(id, library_id, display_name, media_kind)
             VALUES('A1','nope','a.mp3','audio')",
            [],
        );
        assert!(rejected.is_err(), "外键应当拒绝不存在的 library");
        let message = rejected.unwrap_err().to_string();
        assert!(message.contains("FOREIGN KEY"), "实际错误：{message}");
    }

    #[test]
    fn a_transcript_segment_cannot_end_before_it_starts() {
        let db = fresh();
        db.execute("INSERT INTO libraries(id,name,root_path) VALUES('lib','L','C:/x')", []).unwrap();
        // v4 的 lessons 只有 (id, data)。本轮不改它的结构。
        db.execute("INSERT INTO lessons(id,data) VALUES('L1','{}')", []).unwrap();
        db.execute(
            "INSERT INTO objects(sha256,byte_size,media_kind) VALUES(?1,1,'audio')",
            ["a".repeat(64)],
        ).unwrap();
        db.execute(
            "INSERT INTO assets(id,library_id,display_name,media_kind,current_sha)
             VALUES('A1','lib','a.mp3','audio',?1)",
            ["a".repeat(64)],
        ).unwrap();
        db.execute(
            "INSERT INTO transcript_revisions(lesson_id,asset_id) VALUES('L1','A1')",
            [],
        ).unwrap();

        let rejected = db.execute(
            "INSERT INTO transcript_segments(revision_id,ordinal,start_ms,end_ms,text)
             VALUES(1,0,5000,1000,'bad')",
            [],
        );
        assert!(rejected.is_err(), "CHECK 应当拒绝 end_ms < start_ms");
    }

    #[test]
    fn an_object_cannot_be_deleted_while_an_asset_still_points_at_it() {
        let db = fresh();
        db.execute("INSERT INTO libraries(id,name,root_path) VALUES('lib','L','C:/x')", []).unwrap();
        let sha = "b".repeat(64);
        db.execute(
            "INSERT INTO objects(sha256,byte_size,media_kind) VALUES(?1,1,'audio')",
            [&sha],
        ).unwrap();
        db.execute(
            "INSERT INTO assets(id,library_id,display_name,media_kind,current_sha)
             VALUES('A1','lib','a.mp3','audio',?1)",
            [&sha],
        ).unwrap();

        let rejected = db.execute("DELETE FROM objects WHERE sha256=?1", [&sha]);
        assert!(rejected.is_err(), "RESTRICT 应当拒绝删除仍被引用的对象");
    }

    #[test]
    fn upgrading_a_v4_library_keeps_the_existing_rows() {
        // 先造一个 v4 的库：只有 v4 的表与数据，版本号停在 4。
        let mut db = Connection::open_in_memory().expect("open");
        configure(&db).expect("configure");
        db.execute_batch(super::SCHEMA).expect("v1 tables");
        db.execute_batch(super::SOURCE_SCHEMA).expect("v2 tables");
        db.execute_batch(super::QUEUE_SCHEMA).expect("v3 tables");
        db.execute_batch(super::CLOUD_ATTEMPT_SCHEMA).expect("v4 tables");
        db.pragma_update(None, "user_version", 4).expect("set v4");
        db.execute(
            "INSERT INTO lessons(id,data) VALUES('old','{\"title\":\"旧课堂\"}')",
            [],
        ).unwrap();

        migrate_library_schema(&mut db, None).expect("migrate to 5");

        let version: u32 = db
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 7);

        // 旧数据一行不少，一个字不改。
        let data: String = db
            .query_row("SELECT data FROM lessons WHERE id='old'", [], |row| row.get(0))
            .expect("旧课堂仍在");
        assert_eq!(data, "{\"title\":\"旧课堂\"}");

        // 新表已就位。
        let libraries: i64 = db
            .query_row("SELECT count(*) FROM libraries", [], |row| row.get(0))
            .unwrap();
        assert_eq!(libraries, 0, "建表不应写入任何 Library 记录");
    }

    #[test]
    fn a_library_from_a_newer_app_is_refused() {
        let mut db = Connection::open_in_memory().expect("open");
        db.pragma_update(None, "user_version", 99).expect("set 99");
        let outcome = migrate_library_schema(&mut db, None);
        assert!(outcome.is_err(), "更高版本必须拒绝，而不是尝试迁移");
        assert!(outcome.unwrap_err().contains("99"));
    }

    #[test]
    fn migrating_twice_is_a_no_op() {
        let mut db = fresh();
        // 第一次已在 fresh() 里完成，这里再跑一次。
        migrate_library_schema(&mut db, None).expect("second migrate");
        let version: u32 = db
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 7);
    }

    #[test]
    fn the_layout_version_is_recorded() {
        let db = fresh();
        let value: String = db
            .query_row(
                "SELECT value FROM app_settings WHERE key='storage.layout_version'",
                [],
                |row| row.get(0),
            )
            .expect("layout_version");
        assert_eq!(value, "1");
    }
}
