use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;
type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
pub fn load(db: &Connection, id: &str) -> Result<Value> {
    let raw: String = db
        .query_row("SELECT data FROM lessons WHERE id=?1", [id], |r| r.get(0))
        .map_err(err)?;
    serde_json::from_str(&raw).map_err(err)
}
pub fn save(db: &Connection, lesson: &Value) -> Result<()> {
    db.execute("INSERT INTO lessons(id,data) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET data=excluded.data",params![lesson["id"].as_str(),lesson.to_string()]).map_err(err)?;
    Ok(())
}

// Capture source notes before invalidating any of their positional indices.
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

pub fn publish_notes(lesson: &mut Value, summary: Value, timestamp: String) {
    if lesson["summary"].is_array() {
        let previous = json!({
            "summary": lesson["summary"],
            "version": lesson["summary_version"],
            "created_at": lesson["summary_created_at"],
            "sources": if lesson["summary_sources"].is_object() {
                lesson["summary_sources"].clone()
            } else {
                note_sources(lesson)
            },
        });
        if !lesson["note_versions"].is_array() {
            lesson["note_versions"] = json!([]);
        }
        lesson["note_versions"].as_array_mut().unwrap().push(previous);
    }
    lesson["summary"] = summary;
    lesson["summary_version"] = json!(2);
    lesson["summary_created_at"] = json!(timestamp);
    lesson["summary_sources"] = note_sources(lesson);
    lesson["summary_dirty"] = json!(false);
}
pub fn kind(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "wav" | "mp3" | "m4a" => Some("audio"),
        "pdf" | "pptx" => Some("slides"),
        "jpg" | "jpeg" | "png" | "heic" => Some("images"),
        _ => None,
    }
}
pub fn import_files(
    root: &Path,
    db: &Connection,
    id: Option<String>,
    course: String,
    title: String,
    date: String,
    paths: Vec<PathBuf>,
) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut lesson = match id {
        Some(id) => {
            let queued: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM jobs WHERE lesson=?1)",
                    [&id],
                    |r| r.get(0),
                )
                .map_err(err)?;
            if queued {
                return Err("课堂正在处理或排队，稍后再补充资料".into());
            }
            load(db, &id)?
        }
        None => {
            json!({"id":Uuid::new_v4().to_string(),"course":course,"title":title,"date":date,"assets":[],"results":{},"edits":{},"history":[]})
        }
    };
    let sid = lesson["id"].as_str().unwrap().to_owned();
    if lesson["assets"].as_array().unwrap().is_empty()
        && !paths.iter().any(|p| kind(p) == Some("audio"))
    {
        return Err("新课堂需要至少一份音频".into());
    }
    let mut copied = vec![];
    let result = (|| {
        for picked in paths {
            let path = picked.as_path();
            let category = kind(path).ok_or("不支持的格式")?;
            let name = path.file_name().ok_or("无文件名")?.to_string_lossy();
            let size = fs::metadata(path).map_err(err)?.len();
            if size == 0 {
                return Err("文件为空".into());
            }
            let aid = Uuid::new_v4().to_string();
            let dir = root.join("assets").join(category).join(&sid);
            fs::create_dir_all(&dir).map_err(err)?;
            let dest = dir.join(format!(
                "{aid}.{}",
                path.extension().unwrap().to_string_lossy()
            ));
            copied.push(dest.clone());
            let size = fs::copy(path, &dest).map_err(err)?;
            let mut digest = Sha256::new();
            std::io::copy(&mut fs::File::open(&dest).map_err(err)?, &mut digest).map_err(err)?;
            let hash = format!("{:x}", digest.finalize());
            if lesson["assets"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["sha256"] == hash)
            {
                return Err(format!("疑似重复文件：{name}"));
            }

            lesson["assets"].as_array_mut().unwrap().push(
                json!({"id":aid,"name":name,"kind":category,"path":dest,"size":size,"sha256":hash}),
            );
        }
        mark_notes_dirty(&mut lesson);
        lesson["status"] = json!("待处理");
        save(db, &lesson)?;
        Ok(sid)
    })();
    if result.is_err() {
        for file in copied {
            let _ = fs::remove_file(file);
        }
    }
    result
}
