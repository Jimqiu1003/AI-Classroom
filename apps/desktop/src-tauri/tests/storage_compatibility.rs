use classroom_storage::{load, save};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};
use uuid::Uuid;

const ASSET: &str = "71eca71a-0dee-4be6-8b1a-89b600000001";
const SOURCE_HASH: &str = "6f226ebd049ac2857223d5b7c32b98b1ee429985dc9db50e4a770702f173280b";
const NOTE_STATUS: &str =
    r#"71eca71a-0dee-4be6-8b1a-89b600000001/note/["task",0,"Read chapter 2."]/status"#;

// RC1 (fdf6901), RC2 (cceaa90), and Lab 1.0.0 (6a4b9fa) share these
// tables. The Lab build adds note history within the lesson JSON.
const LEGACY_SCHEMA: &str = "
    PRAGMA journal_mode = WAL;
    CREATE TABLE lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL);
    CREATE TABLE courses(name TEXT PRIMARY KEY);
    CREATE TABLE jobs(lesson TEXT PRIMARY KEY);
    CREATE TABLE cloud_requests(
        sent_at TEXT DEFAULT CURRENT_TIMESTAMP, model TEXT, usage TEXT,
        text_chars INTEGER, images INTEGER
    );
    CREATE TRIGGER lesson_course AFTER INSERT ON lessons BEGIN
        INSERT OR IGNORE INTO courses VALUES(json_extract(NEW.data,'$.course'));
    END;
";

struct FixtureDirectory(PathBuf);

impl FixtureDirectory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("classroom-storage-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).expect("create isolated classroom fixture directory");
        Self(path)
    }
}

impl Drop for FixtureDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn round_trip(fixture: &str) -> Value {
    let dir = FixtureDirectory::new();
    let db_path = dir.0.join("classroom.db");
    let mut expected: Value = serde_json::from_str(fixture).expect("parse classroom fixture");
    let source = dir.0.join("synthetic-source.wav");
    expected["assets"][0]["path"] = json!(source);
    let id = expected["id"].as_str().expect("lesson ID");

    // Seed with SQL so the test does not rely on the writer to create its input.
    {
        let db = Connection::open(&db_path).expect("open isolated database");
        db.execute_batch(LEGACY_SCHEMA)
            .expect("create legacy schema");
        db.execute(
            "INSERT INTO lessons (id, data) VALUES (?1, ?2)",
            params![id, expected.to_string()],
        )
        .expect("seed legacy record");
    }

    {
        let db = Connection::open(&db_path).expect("open seeded database");
        let mut loaded = load(&db, id).expect("read legacy lesson");
        assert_eq!(loaded, expected);
        assert_eq!(loaded["assets"][0]["id"], ASSET);
        assert_eq!(loaded["assets"][0]["sha256"], SOURCE_HASH);
        assert_eq!(loaded["assets"][0]["path"], json!(source));
        assert_eq!(loaded["edits"][format!("{ASSET}/row/0")], "Read chapter 2.");
        assert_eq!(loaded["edits"][NOTE_STATUS], "已确认");
        assert_eq!(loaded["history"][1]["key"], NOTE_STATUS);
        assert_eq!(
            loaded["results"][format!("{ASSET}/asr")][0]["text"],
            "Read chapter two."
        );

        loaded["title"] = json!("Renamed synthetic classroom");
        save(&db, &loaded).expect("save an unrelated title change");
    }

    let db = Connection::open(&db_path).expect("reopen after saving");
    let reopened = load(&db, id).expect("read persisted lesson");
    expected["title"] = json!("Renamed synthetic classroom");
    assert_eq!(
        reopened, expected,
        "the title change must preserve the legacy fields"
    );
    let course: String = db
        .query_row("SELECT name FROM courses", [], |row| row.get(0))
        .expect("read course from legacy schema");
    assert_eq!(reopened["course"], course);
    reopened
}

#[test]
fn rc1_preserves_unversioned_summary() {
    let lesson = round_trip(include_str!("fixtures/rc1.json"));
    assert!(lesson.get("summary_version").is_none());
    assert!(lesson["summary"][0].get("kind").is_none());
    assert_eq!(
        lesson["summary"][0]["sources"],
        json!([format!("{ASSET}/0")])
    );
}

#[test]
fn rc2_preserves_version_two_summary_and_archive_state() {
    let lesson = round_trip(include_str!("fixtures/rc2.json"));
    assert_eq!(lesson["summary_version"], 2);
    assert_eq!(lesson["summary"][0]["kind"], "task");
    assert_eq!(lesson["summary"][0]["schema_version"], 2);
    assert_eq!(lesson["archived_at"], "2026-11-24 19:00:00");
}

#[test]
fn lab_preserves_published_note_history_and_source_snapshots() {
    let lesson = round_trip(include_str!("fixtures/lab-1.0.0.json"));
    assert_eq!(lesson["summary_dirty"], true);
    assert_eq!(lesson["summary_created_at"], "2026-11-24 19:15:00");
    assert_eq!(lesson["summary_sources"][ASSET][0]["source"], 0);
    assert_eq!(
        lesson["results"][format!("{ASSET}/notes")][0]["text"],
        "Regenerated working note."
    );
    let previous = &lesson["note_versions"][0];
    assert_eq!(
        previous["summary"][0]["sources"],
        json!([format!("{ASSET}/0")])
    );
    assert_eq!(previous["sources"][ASSET][0]["text"], "Read chapter 2.");
}
