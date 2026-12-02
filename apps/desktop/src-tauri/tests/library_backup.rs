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

/// The bundle has to describe itself. Without an identity and real counts a
/// restore cannot tell "this backup is what it says" from "this backup is
/// whatever happens to be on disk".
#[test]
fn a_bundle_records_its_identity_scope_and_counts() {
    let fixture = LibraryFixture::new();
    let backup = fixture.sandbox.join("backup");
    backup_library(&fixture.db, &fixture.root, &backup).unwrap();

    let manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(backup.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["version"], 2);
    assert!(manifest["backup_id"].as_str().is_some_and(|id| !id.is_empty()));
    assert_eq!(manifest["backup_scope"], "full");
    assert!(manifest["created_at"].as_str().is_some());
    // Counted from the snapshot, and this fixture really has one lesson.
    assert_eq!(manifest["counts"]["lessons"], 1);
    assert!(manifest["databases"]["global.db"].as_str().is_some());
    // The external PDF is named, and explicitly not included.
    let external = manifest["external_refs"]
        .as_array()
        .expect("清单应记录库外资料");
    assert_eq!(external.len(), 1);
    assert_eq!(external[0]["included"], false);
    assert_eq!(external[0]["missing"], false);
    assert!(external[0]["path"]
        .as_str()
        .is_some_and(|path| path.ends_with("reference-only.pdf")));
}

/// A bundle whose database no longer holds the rows its manifest promised is a
/// bundle that cannot be trusted, even if every hash still matches.
#[test]
fn a_restore_refuses_a_bundle_whose_row_counts_disagree() {
    let fixture = LibraryFixture::new();
    let backup = fixture.sandbox.join("backup");
    let restored = fixture.sandbox.join("restored");
    backup_library(&fixture.db, &fixture.root, &backup).unwrap();

    // Rewrite the manifest to promise rows nobody backed up, then re-seal the
    // database hash so only the count check can catch it.
    let mut manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(backup.join("manifest.json")).unwrap()).unwrap();
    manifest["counts"]["lessons"] = serde_json::json!(99);
    fs::write(
        backup.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let error = restore_library_backup(&backup, &restored).unwrap_err();
    assert!(
        error.contains("lessons"),
        "拒绝的原因必须点名是哪张表，got: {error}"
    );
    assert!(!restored.join("database").exists(), "失败不得留下半个库");
}

/// Material outside the library cannot be inside the bundle. The restore says so
/// instead of quietly returning a library whose assets point at nothing.
#[test]
fn a_restore_reports_external_material_it_cannot_verify() {
    let fixture = LibraryFixture::new();
    let backup = fixture.sandbox.join("backup");
    let restored = fixture.sandbox.join("restored");
    backup_library(&fixture.db, &fixture.root, &backup).unwrap();
    // The original is gone by the time the user restores.
    fs::remove_file(fixture.sandbox.join("reference-only.pdf")).unwrap();

    let report = restore_library_backup(&backup, &restored).unwrap();
    assert_eq!(report.lessons, 1);
    assert!(report.files >= 2);
    assert_eq!(report.external_present.len(), 0);
    assert_eq!(
        report.external_missing.len(),
        1,
        "缺失的库外资料必须被点名，而不是显示成可用"
    );
    assert!(report.external_missing[0].ends_with("reference-only.pdf"));
}

/// A bundle written by the previous release must still restore: a user reaches
/// for a backup after an upgrade, not before.
#[test]
fn a_version_one_bundle_still_restores() {
    let fixture = LibraryFixture::new();
    let backup = fixture.sandbox.join("backup");
    let restored = fixture.sandbox.join("restored");
    backup_library(&fixture.db, &fixture.root, &backup).unwrap();

    // Strip every version-2 field, leaving exactly the original shape.
    let full: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(backup.join("manifest.json")).unwrap()).unwrap();
    let legacy = serde_json::json!({
        "version": 1,
        "source_root": full["source_root"],
        "database_sha256": full["database_sha256"],
        "files": full["files"],
    });
    fs::write(
        backup.join("manifest.json"),
        serde_json::to_vec_pretty(&legacy).unwrap(),
    )
    .unwrap();
    // The extra databases are not part of a v1 bundle.
    fs::remove_dir_all(backup.join("database")).unwrap();

    let report = restore_library_backup(&backup, &restored).unwrap();
    assert_eq!(report.lessons, 1);
    let db = Connection::open(restored.join("database/classroom.db")).unwrap();
    assert_eq!(load(&db, "lesson").unwrap()["edits"]["audio/row/0"], "人工修订");
}
