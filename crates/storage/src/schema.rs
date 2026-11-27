use super::{create_database_snapshot, err, Result};
use rusqlite::{Connection, TransactionBehavior};
use std::{fs, path::Path};
use uuid::Uuid;

const SCHEMA_VERSION: u32 = 4;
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
    CREATE TABLE IF NOT EXISTS job_queue_order(
        lesson TEXT PRIMARY KEY, priority INTEGER NOT NULL CHECK(priority BETWEEN 0 AND 3),
        queued_at INTEGER NOT NULL DEFAULT (unixepoch())
    );
    CREATE TRIGGER IF NOT EXISTS forget_job_queue_order AFTER DELETE ON jobs BEGIN
        DELETE FROM job_queue_order WHERE lesson=OLD.lesson;
    END;
";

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
        0..=3 => {}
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
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)
        .map_err(err)?;
    tx.commit().map_err(err)
}
