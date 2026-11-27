use classroom_storage::{backup_library, load, restore_library_backup, save};
use rusqlite::Connection;
use serde_json::json;
use std::{fs, path::PathBuf};
use uuid::Uuid;

struct LibraryFixture {
    sandbox: PathBuf,
    root: PathBuf,
    db: Connection,
}

impl LibraryFixture {
    fn new() -> Self {
        let sandbox = std::env::temp_dir().join(format!("library-backup-{}", Uuid::new_v4()));
        fs::create_dir(&sandbox).unwrap();
        let root = sandbox.join("original");
        fs::create_dir(&root).unwrap();
        let db = Connection::open(root.join("fixture.db")).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL);",
        )
        .unwrap();
        let source = root.join("assets/audio/source.wav");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, b"synthetic audio").unwrap();
        let preview = root.join("derived/visual-analysis/first.png");
        fs::create_dir_all(preview.parent().unwrap()).unwrap();
        fs::write(&preview, b"synthetic preview").unwrap();
        let external = sandbox.join("reference-only.pdf");
        fs::write(&external, b"external reference").unwrap();
        save(
            &db,
            &json!({
                "id": "lesson",
                "assets": [{"path": source}, {"path": external}],
                "results": {"slides/vision": [{"preview": preview}]},
                "edits": {"audio/row/0": "人工修订"},
                "history": [{"key": "audio/row/0", "old": null, "new": "人工修订"}],
            }),
        )
        .unwrap();
        Self { sandbox, root, db }
    }
}

impl Drop for LibraryFixture {
    fn drop(&mut self) {
        // Drop the file connection before removing its directory on Windows.
        if let Ok(replacement) = Connection::open_in_memory() {
            let old = std::mem::replace(&mut self.db, replacement);
            drop(old);
        }
        let _ = fs::remove_dir_all(&self.sandbox);
    }
}

#[test]
fn restores_owned_files_and_rebases_paths_without_rewriting_external_references() {
    let fixture = LibraryFixture::new();
    let backup = fixture.sandbox.join("backup");
    let restored = fixture.sandbox.join("restored");
    let original = load(&fixture.db, "lesson").unwrap();
    backup_library(&fixture.db, &fixture.root, &backup).unwrap();
    restore_library_backup(&backup, &restored).unwrap();
    assert!(restore_library_backup(&backup, &restored).is_err());

    let db = Connection::open(restored.join("database/classroom.db")).unwrap();
    let lesson = load(&db, "lesson").unwrap();
    let restored = restored.canonicalize().unwrap();
    let source = restored.join("assets/audio/source.wav");
    let preview = restored.join("derived/visual-analysis/first.png");
    assert_eq!(lesson["assets"][0]["path"], json!(source));
    assert_eq!(
        lesson["results"]["slides/vision"][0]["preview"],
        json!(preview)
    );
    assert_eq!(lesson["assets"][1], original["assets"][1]);
    assert_eq!(lesson["edits"], original["edits"]);
    assert_eq!(lesson["history"], original["history"]);
    assert_eq!(fs::read(source).unwrap(), b"synthetic audio");
    assert_eq!(fs::read(preview).unwrap(), b"synthetic preview");
    assert!(!backup.join("reference-only.pdf").exists());
    assert_eq!(load(&fixture.db, "lesson").unwrap(), original);
}

#[test]
fn rejects_tampered_bundles_without_creating_a_restored_database() {
    let fixture = LibraryFixture::new();
    let backup = fixture.sandbox.join("backup");
    let restored = fixture.sandbox.join("restored");
    backup_library(&fixture.db, &fixture.root, &backup).unwrap();

    fs::write(backup.join("assets/audio/source.wav"), b"modified").unwrap();
    assert!(restore_library_backup(&backup, &restored).is_err());
    assert!(!restored.exists());
    assert_eq!(
        fs::read(fixture.root.join("assets/audio/source.wav")).unwrap(),
        b"synthetic audio"
    );

    fs::write(backup.join("assets/audio/source.wav"), b"synthetic audio").unwrap();
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(backup.join("manifest.json")).unwrap()).unwrap();
    manifest["files"]["assets/../../escape.wav"] = json!("invalid");
    fs::write(
        backup.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    assert!(restore_library_backup(&backup, &restored).is_err());
    assert!(!restored.exists());
    assert!(!fixture.sandbox.join("escape.wav").exists());
}

#[test]
fn missing_or_changed_owned_material_is_not_published_as_a_complete_backup() {
    let fixture = LibraryFixture::new();
    let backup = fixture.sandbox.join("backup");
    let mut lesson = load(&fixture.db, "lesson").unwrap();
    lesson["assets"][0]["sha256"] = json!("wrong");
    save(&fixture.db, &lesson).unwrap();
    assert!(backup_library(&fixture.db, &fixture.root, &backup).is_err());
    assert!(!backup.exists());

    lesson["assets"][0]
        .as_object_mut()
        .unwrap()
        .remove("sha256");
    save(&fixture.db, &lesson).unwrap();
    fs::remove_file(fixture.root.join("assets/audio/source.wav")).unwrap();
    assert!(backup_library(&fixture.db, &fixture.root, &backup).is_err());
    assert!(!backup.exists());
}
