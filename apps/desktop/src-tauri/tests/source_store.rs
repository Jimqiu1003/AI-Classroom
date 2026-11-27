use classroom_storage::{
    backup_library, import_files, load, migrate_library_schema, recover_source_imports,
    remove_lesson, restore_library_backup, restore_removed_lesson, Sources,
};
use rusqlite::{params, Connection};
use std::{fs, path::PathBuf};
use uuid::Uuid;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("classroom-source-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn database() -> Connection {
    let mut db = Connection::open_in_memory().unwrap();
    migrate_library_schema(&mut db, None).unwrap();
    db
}
fn count(db: &Connection, sql: &str) -> usize {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn imports_owned_bytes_once_and_preserves_originals_on_duplicate_failure() {
    let fixture = Scratch::new();
    let input = fixture.0.join("selected.wav");
    let root = fixture.0.join("library");
    fs::create_dir(&root).unwrap();
    fs::write(&input, b"synthetic audio").unwrap();
    let mut db = database();

    let id = import_files(
        &root,
        &mut db,
        None,
        "Math".into(),
        "Class".into(),
        "2026-11-26".into(),
        Sources::Copy(vec![input.clone()]),
    )
    .unwrap();
    let lesson = load(&db, &id).unwrap();
    let path = PathBuf::from(lesson["assets"][0]["path"].as_str().unwrap());
    assert!(path.starts_with(root.join("assets/audio")));
    assert_eq!(lesson["assets"][0]["storage"], "owned");
    assert_eq!(fs::read(&path).unwrap(), b"synthetic audio");

    assert!(import_files(
        &root,
        &mut db,
        Some(id.clone()),
        "".into(),
        "".into(),
        "".into(),
        Sources::Copy(vec![input.clone()])
    )
    .is_err());
    assert_eq!(load(&db, &id).unwrap(), lesson);
    assert_eq!(fs::read(&input).unwrap(), b"synthetic audio");
    assert_eq!(fs::read(path).unwrap(), b"synthetic audio");
    assert_eq!(count(&db, "SELECT COUNT(*) FROM source_imports"), 0);
}

#[test]
fn recovers_interrupted_publication_without_exposing_an_incomplete_lesson() {
    let fixture = Scratch::new();
    let mut db = database();
    let input = fixture.0.join("selected.wav");
    fs::write(&input, b"committed").unwrap();
    let id = import_files(
        &fixture.0,
        &mut db,
        None,
        "Math".into(),
        "Class".into(),
        "2026-11-26".into(),
        Sources::Copy(vec![input]),
    )
    .unwrap();
    let lesson = load(&db, &id).unwrap();
    let completed = PathBuf::from(lesson["assets"][0]["path"].as_str().unwrap());
    let asset = Uuid::new_v4().to_string();
    let published = completed.parent().unwrap().join(format!("{asset}.wav"));
    let partial = completed
        .parent()
        .unwrap()
        .join(format!("{asset}.wav.partial"));
    fs::write(&published, b"unclaimed publication").unwrap();
    fs::write(&partial, b"incomplete").unwrap();
    db.execute(
        "INSERT INTO source_imports VALUES (?1,?2,?3,'wav')",
        params![Uuid::new_v4().to_string(), id, asset],
    )
    .unwrap();

    recover_source_imports(&fixture.0, &db).unwrap();
    recover_source_imports(&fixture.0, &db).unwrap();
    assert!(!published.exists() && !partial.exists());
    assert_eq!(fs::read(completed).unwrap(), b"committed");
    assert_eq!(load(&db, &id).unwrap(), lesson);
    assert_eq!(
        fs::read_dir(fixture.0.join(".source-recovery"))
            .unwrap()
            .count(),
        2
    );
    assert_eq!(count(&db, "SELECT COUNT(*) FROM source_imports"), 0);
}

#[test]
fn removed_lessons_keep_bytes_and_restore_after_backup_relocation() {
    let fixture = Scratch::new();
    let root = fixture.0.join("active");
    fs::create_dir(&root).unwrap();
    let selected = fixture.0.join("selected.wav");
    fs::write(&selected, b"owned").unwrap();
    let mut db = database();
    let id = import_files(
        &root,
        &mut db,
        None,
        "Math".into(),
        "Class".into(),
        "2026-11-26".into(),
        Sources::Copy(vec![selected.clone()]),
    )
    .unwrap();
    let original = load(&db, &id).unwrap();
    let asset = PathBuf::from(original["assets"][0]["path"].as_str().unwrap());
    db.execute("INSERT INTO jobs VALUES (?1)", [&id]).unwrap();
    assert!(remove_lesson(&mut db, &id).is_err());
    db.execute("DELETE FROM jobs", []).unwrap();
    remove_lesson(&mut db, &id).unwrap();
    assert!(load(&db, &id).is_err());
    assert_eq!(fs::read(asset).unwrap(), b"owned");
    assert_eq!(fs::read(selected).unwrap(), b"owned");

    let backup = fixture.0.join("backup");
    let restored = fixture.0.join("restored");
    backup_library(&db, &root, &backup).unwrap();
    restore_library_backup(&backup, &restored).unwrap();
    let mut copied = Connection::open(restored.join("database/classroom.db")).unwrap();
    assert!(load(&copied, &id).is_err());
    restore_removed_lesson(&mut copied, &id).unwrap();
    let lesson = load(&copied, &id).unwrap();
    assert_eq!(count(&copied, "SELECT COUNT(*) FROM removed_lessons"), 0);
    assert_eq!(lesson["assets"][0]["id"], original["assets"][0]["id"]);
    let restored_path = PathBuf::from(lesson["assets"][0]["path"].as_str().unwrap());
    assert!(restored_path.starts_with(restored.canonicalize().unwrap()));
    assert_eq!(fs::read(restored_path).unwrap(), b"owned");
}

#[test]
fn external_references_are_opt_in_and_refuse_changed_or_missing_originals() {
    let fixture = Scratch::new();
    let root = fixture.0.join("active");
    fs::create_dir(&root).unwrap();
    let selected = fixture.0.join("reference.wav");
    fs::write(&selected, b"source bytes").unwrap();
    let mut db = database();
    let id = import_files(
        &root,
        &mut db,
        None,
        "Math".into(),
        "Reference".into(),
        "2026-11-26".into(),
        Sources::Reference(vec![selected.clone()]),
    )
    .unwrap();
    let lesson = load(&db, &id).unwrap();
    let asset = &lesson["assets"][0];
    assert_eq!(asset["storage"], "external");
    assert!(!root.join("assets").exists());
    assert_eq!(
        classroom_storage::verify_external_source(asset).unwrap(),
        Some(selected.canonicalize().unwrap())
    );
    fs::write(&selected, b"changed data").unwrap();
    assert!(classroom_storage::verify_external_source(asset)
        .unwrap_err()
        .contains("已发生变化"));
    remove_lesson(&mut db, &id).unwrap();
    assert_eq!(fs::read(&selected).unwrap(), b"changed data");
    fs::rename(&selected, selected.with_extension("moved")).unwrap();
    assert!(classroom_storage::verify_external_source(asset)
        .unwrap_err()
        .contains("无法读取"));
}
