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
    assert_eq!(version(&db), 7);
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
    db.pragma_update(None, "user_version", 8).unwrap();
    assert!(migrate_library_schema(&mut db, Some(&scratch.0)).is_err());
    assert_eq!(version(&db), 8);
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
