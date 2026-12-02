use super::{err, source::checked_dir, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};
use uuid::Uuid;

/// Publish an immutable JSON artifact and return its portable content hash.
/// The caller saves the reference only after publication succeeds.
pub fn publish_artifact(root: &Path, value: &Value) -> Result<String> {
    let buffer = serde_json::to_vec(value).map_err(err)?;
    let hash = format!("{:x}", Sha256::digest(&buffer));
    let directory = checked_dir(&checked_dir(root, "derived", true)?, "artifacts", true)?;
    let target = directory.join(format!("{hash}.json"));
    if target.try_exists().map_err(err)? {
        read_artifact(root, &hash)?;
        return Ok(hash);
    }

    let temporary = directory.join(format!("{}.partial", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(err)?;
    let result = (|| {
        file.write_all(&buffer).map_err(err)?;
        file.sync_all().map_err(err)?;
        drop(file);
        match fs::hard_link(&temporary, &target) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                read_artifact(root, &hash).map(|_| ())
            }
            Err(error) => Err(err(error)),
        }
    })();
    let _ = fs::remove_file(temporary);
    result?;
    Ok(hash)
}

pub fn read_artifact(root: &Path, hash: &str) -> Result<Value> {
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("无效产物哈希".into());
    }
    let directory = checked_dir(&checked_dir(root, "derived", false)?, "artifacts", false)?;
    let target = directory.join(format!("{hash}.json"));
    let metadata = fs::symlink_metadata(&target).map_err(err)?;
    if !metadata.is_file() || super::library_backup::is_link(&metadata) {
        return Err("产物路径不是普通文件".into());
    }
    let bytes = fs::read(target).map_err(err)?;
    if format!("{:x}", Sha256::digest(&bytes)) != hash {
        return Err("课堂产物校验失败".into());
    }
    serde_json::from_slice(&bytes).map_err(err)
}

/// Where a published artifact lives, relative to the library root.
pub fn artifact_path(hash: &str) -> String {
    format!("derived/artifacts/{hash}.json")
}

/// Index one published artifact and the lesson that references it.
///
/// The file is written first and this runs second, on purpose: a published file
/// with no row is recoverable (see [`backfill_artifacts`]), while a row pointing
/// at a file that does not exist is a lie the GC and the restore path would both
/// act on.
///
/// Returns whether a **new** lesson→artifact reference was created. An already
/// indexed artifact is not counted again: callers use the count to report what a
/// backfill actually repaired, and "2" every start would be a false alarm.
pub fn register_artifact(
    db: &Connection,
    lesson_id: &str,
    kind: &str,
    hash: &str,
) -> Result<bool> {
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("无效产物哈希".into());
    }
    let library: Option<String> = db
        .query_row(
            "SELECT library_id FROM lessons WHERE id=?1",
            [lesson_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(err)?
        .flatten();
    let Some(library_id) = library else {
        return Ok(false);
    };
    db.execute(
        "INSERT OR IGNORE INTO artifacts(id, library_id, kind, source_sha, path)
         VALUES(?1, ?2, ?3, NULL, ?4)",
        params![hash, library_id, kind, artifact_path(hash)],
    )
    .map_err(err)?;
    let created = db
        .execute(
            "INSERT OR IGNORE INTO artifact_refs(artifact_id, lesson_id, role) VALUES(?1, ?2, ?3)",
            params![hash, lesson_id, kind],
        )
        .map_err(err)?;
    Ok(created == 1)
}

/// Register every artifact a lesson's record names.
///
/// This is the recovery path for "the file was published and the row was not":
/// the lesson JSON is the authority on which artifacts belong to it, so walking it
/// costs nothing extra and repairs whatever a crash interrupted. It never invents
/// an owner — a lesson with no library is skipped, not guessed at.
pub fn register_lesson_artifacts(db: &Connection, lesson: &Value) -> Result<u64> {
    let Some(lesson_id) = lesson["id"].as_str() else {
        return Ok(0);
    };
    let mut registered = 0;
    let mut record = |kind: &str, hash: Option<&str>| -> Result<()> {
        let Some(hash) = hash else { return Ok(()) };
        if register_artifact(db, lesson_id, kind, hash)? {
            registered += 1;
        }
        Ok(())
    };
    for (key, hash) in lesson["artifacts"].as_object().into_iter().flatten() {
        record(key, hash.as_str())?;
    }
    record("summary", lesson["summary_artifact"].as_str())?;
    Ok(registered)
}

/// Backfill the registry for every lesson in the database.
///
/// Used at startup so that a library upgraded from a build that never wrote the
/// registry gets one. Returns how many references were newly indexed.
pub fn backfill_artifacts(db: &Connection) -> Result<u64> {
    let mut statement = db
        .prepare("SELECT data FROM lessons WHERE data IS NOT NULL")
        .map_err(err)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(err)?;
    let mut total = 0;
    for row in rows {
        let raw = row.map_err(err)?;
        // A lesson whose JSON does not parse is a separate problem; the backfill
        // skips it rather than failing the whole startup.
        if let Ok(lesson) = serde_json::from_str::<Value>(&raw) {
            total += register_lesson_artifacts(db, &lesson)?;
        }
    }
    Ok(total)
}

pub fn mark_notes_dirty(lesson: &mut Value) {
    if lesson["summary"].is_array() {
        if !lesson["summary_sources"].is_object() {
            lesson["summary_sources"] = note_sources(lesson);
        }
        lesson["summary_dirty"] = json!(true);
    }
}

fn note_sources(lesson: &Value) -> Value {
    let mut sources = serde_json::Map::new();
    for asset in lesson["assets"].as_array().into_iter().flatten() {
        if let Some(id) = asset["id"].as_str() {
            let notes = &lesson["results"][format!("{id}/notes")];
            if notes.is_array() {
                sources.insert(id.to_owned(), notes.clone());
            }
        }
    }
    Value::Object(sources)
}

pub fn publish_notes(
    root: &Path,
    lesson: &mut Value,
    summary: Value,
    timestamp: String,
) -> Result<()> {
    let sources = note_sources(lesson);
    let hash = publish_artifact(
        root,
        &json!({"summary": summary, "sources": sources, "version": 2}),
    )?;
    if lesson["summary"].is_array() {
        let previous = json!({
            "summary": lesson["summary"],
            "version": lesson["summary_version"],
            "created_at": lesson["summary_created_at"],
            "artifact": lesson["summary_artifact"],
            "sources": if lesson["summary_sources"].is_object() {
                lesson["summary_sources"].clone()
            } else {
                note_sources(lesson)
            },
        });
        if !lesson["note_versions"].is_array() {
            lesson["note_versions"] = json!([]);
        }
        lesson["note_versions"]
            .as_array_mut()
            .ok_or("无效的笔记版本记录")?
            .push(previous);
    }
    lesson["summary"] = summary;
    lesson["summary_version"] = json!(2);
    lesson["summary_created_at"] = json!(timestamp);
    lesson["summary_sources"] = sources;
    lesson["summary_artifact"] = json!(hash);
    lesson["summary_dirty"] = json!(false);
    Ok(())
}

#[cfg(test)]
mod registry_tests {
    use super::*;
    use crate::schema;

    fn library() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        schema::configure(&db).unwrap();
        schema::migrate_library_schema(&mut db, None).unwrap();
        db.execute_batch(
            "INSERT INTO libraries(id,name,root_path) VALUES('lib','L','C:\\classroom');
             INSERT INTO lessons(id,data,library_id,title) VALUES('L1','{}','lib','课');
             INSERT INTO lessons(id,data,library_id,title) VALUES('L2','{}',NULL,'未认领');",
        )
        .unwrap();
        db
    }

    fn hash(seed: &str) -> String {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(seed.as_bytes()))
    }

    #[test]
    fn a_published_artifact_is_indexed_and_linked_to_its_lesson() {
        let db = library();
        let sha = hash("notes");
        assert!(register_artifact(&db, "L1", "asset-1/notes", &sha).unwrap());

        let (kind, path, library_id): (String, Option<String>, String) = db
            .query_row(
                "SELECT kind, path, library_id FROM artifacts WHERE id=?1",
                [&sha],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(kind, "asset-1/notes");
        assert_eq!(path.as_deref(), Some(artifact_path(&sha).as_str()));
        assert_eq!(library_id, "lib");

        let role: String = db
            .query_row(
                "SELECT role FROM artifact_refs WHERE artifact_id=?1 AND lesson_id='L1'",
                [&sha],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(role, "asset-1/notes");
    }

    /// Registering twice is the normal case: the same note text produces the same
    /// hash, and a rerun must not create a second row or a second reference.
    #[test]
    fn registering_the_same_artifact_twice_changes_nothing() {
        let db = library();
        let sha = hash("notes");
        register_artifact(&db, "L1", "asset-1/notes", &sha).unwrap();
        register_artifact(&db, "L1", "asset-1/notes", &sha).unwrap();
        let artifacts: i64 = db
            .query_row("SELECT count(*) FROM artifacts", [], |row| row.get(0))
            .unwrap();
        let refs: i64 = db
            .query_row("SELECT count(*) FROM artifact_refs", [], |row| row.get(0))
            .unwrap();
        assert_eq!((artifacts, refs), (1, 1));
    }

    /// An artifact whose lesson belongs to no library cannot be attributed, and
    /// guessing a library would put it in the wrong backup and the wrong subset.
    #[test]
    fn a_lesson_without_a_library_owns_no_artifacts() {
        let db = library();
        let sha = hash("orphan");
        assert!(!register_artifact(&db, "L2", "notes", &sha).unwrap());
        let artifacts: i64 = db
            .query_row("SELECT count(*) FROM artifacts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(artifacts, 0);
    }

    #[test]
    fn a_malformed_hash_is_refused_rather_than_stored() {
        let db = library();
        assert!(register_artifact(&db, "L1", "notes", "not-a-hash").is_err());
        assert!(register_artifact(&db, "L1", "notes", &"z".repeat(64)).is_err());
    }

    /// The backfill is the recovery path for "the file was published and the row
    /// was not": it reads the ownership the lesson record already states.
    #[test]
    fn the_backfill_indexes_what_a_lesson_already_claims() {
        let db = library();
        let notes = hash("notes");
        let summary = hash("summary");
        db.execute(
            "UPDATE lessons SET data=?1 WHERE id='L1'",
            [serde_json::json!({
                "id": "L1",
                "artifacts": {"asset-1/notes": notes},
                "summary_artifact": summary,
            })
            .to_string()],
        )
        .unwrap();

        assert_eq!(backfill_artifacts(&db).unwrap(), 2);
        let kinds: Vec<String> = db
            .prepare("SELECT kind FROM artifacts ORDER BY kind")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(kinds, vec!["asset-1/notes".to_owned(), "summary".to_owned()]);
        // Running it again is a no-op, which is what makes it safe at every start.
        assert_eq!(backfill_artifacts(&db).unwrap(), 0);
    }
}

