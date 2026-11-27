use super::{err, source::checked_dir, Result};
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
