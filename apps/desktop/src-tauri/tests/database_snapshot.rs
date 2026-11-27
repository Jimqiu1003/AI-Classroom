use classroom_storage::{create_database_snapshot, load, restore_database_snapshot, save};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{fs, path::PathBuf};
use uuid::Uuid;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("classroom-backup-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn backs_up_committed_wal_frames_and_restores_the_original_snapshot() {
    let sandbox = Sandbox::new();
    let original = sandbox.0.join("original.db");
    let source = Connection::open(&original).unwrap();
    source
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL);
             CREATE TABLE courses(name TEXT PRIMARY KEY);",
        )
        .unwrap();
    source
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();

    let fixtures = [
        include_str!("fixtures/rc1.json"),
        include_str!("fixtures/rc2.json"),
        include_str!("fixtures/lab-1.0.0.json"),
    ];
    let lessons: Vec<Value> = fixtures
        .iter()
        .map(|fixture| serde_json::from_str(fixture).unwrap())
        .collect();
    for lesson in &lessons {
        save(&source, lesson).unwrap();
    }
    source
        .execute("INSERT INTO courses VALUES ('Synthetic Mathematics')", [])
        .unwrap();
    assert!(
        fs::metadata(sandbox.0.join("original.db-wal"))
            .unwrap()
            .len()
            > 32
    );
    let main_only = sandbox.0.join("main-only.db");
    fs::copy(&original, &main_only).unwrap();
    let main_only_db = Connection::open(&main_only).unwrap();
    let rows: i64 = main_only_db
        .query_row("SELECT COUNT(*) FROM lessons", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 0, "fixture records must still depend on the WAL");

    let snapshot = create_database_snapshot(&source, &sandbox.0.join("snapshot")).unwrap();
    assert_eq!(fs::read_dir(snapshot.parent().unwrap()).unwrap().count(), 1);
    let snapshot_bytes = fs::read(&snapshot).unwrap();

    let mut later = lessons[0].clone();
    later["title"] = json!("Edited after snapshot");
    save(&source, &later).unwrap();

    let restored = restore_database_snapshot(&snapshot, &sandbox.0.join("restored")).unwrap();
    assert_eq!(fs::read_dir(restored.parent().unwrap()).unwrap().count(), 1);
    let db = Connection::open(restored).unwrap();
    let check: String = db
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(check, "ok");
    for lesson in &lessons {
        assert_eq!(&load(&db, lesson["id"].as_str().unwrap()).unwrap(), lesson);
    }
    let course: String = db
        .query_row("SELECT name FROM courses", [], |row| row.get(0))
        .unwrap();
    assert_eq!(course, "Synthetic Mathematics");
    assert_eq!(load(&source, later["id"].as_str().unwrap()).unwrap(), later);
    let mut restored_edit = lessons[0].clone();
    restored_edit["title"] = json!("Edited only in the restored library");
    save(&db, &restored_edit).unwrap();
    assert_eq!(load(&source, later["id"].as_str().unwrap()).unwrap(), later);
    assert_eq!(fs::read(snapshot).unwrap(), snapshot_bytes);
}

#[test]
fn rejects_existing_destinations_without_overwriting_them() {
    let sandbox = Sandbox::new();
    let source = Connection::open_in_memory().unwrap();
    source
        .execute_batch("CREATE TABLE lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL);")
        .unwrap();
    let snapshot = create_database_snapshot(&source, &sandbox.0.join("snapshot")).unwrap();
    let target = sandbox.0.join("existing");
    fs::create_dir(&target).unwrap();
    let sentinel = target.join("classroom.db");
    fs::write(&sentinel, b"existing database bytes").unwrap();

    assert!(create_database_snapshot(&source, &target).is_err());
    assert!(restore_database_snapshot(&snapshot, &target).is_err());
    assert_eq!(fs::read(sentinel).unwrap(), b"existing database bytes");
    assert_eq!(fs::read_dir(target).unwrap().count(), 1);
}

#[test]
fn failed_or_unpublished_inputs_do_not_leave_a_valid_destination() {
    let sandbox = Sandbox::new();
    let target = sandbox.0.join("output");
    let source = Connection::open_in_memory().unwrap();
    source
        .execute_batch("CREATE TABLE lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL); BEGIN;")
        .unwrap();
    assert!(create_database_snapshot(&source, &target).is_err());
    assert!(!target.exists());
    source.execute_batch("ROLLBACK;").unwrap();

    let snapshot = create_database_snapshot(&source, &sandbox.0.join("snapshot")).unwrap();
    let partial = sandbox.0.join("classroom.db.partial");
    fs::copy(snapshot, &partial).unwrap();
    assert!(restore_database_snapshot(&partial, &target).is_err());
    assert!(!target.exists());

    let corrupt = sandbox.0.join("corrupt.db");
    fs::write(&corrupt, b"not an SQLite database").unwrap();
    assert!(restore_database_snapshot(&corrupt, &target).is_err());
    assert!(!target.exists());

    let unrelated = Connection::open_in_memory().unwrap();
    unrelated
        .execute_batch("CREATE TABLE unrelated(id INTEGER);")
        .unwrap();
    assert!(create_database_snapshot(&unrelated, &target).is_err());
    assert!(!target.exists());
}
