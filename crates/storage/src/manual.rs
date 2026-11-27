use super::{load, save, Result};
use rusqlite::Connection;
use serde_json::json;
use uuid::Uuid;

pub fn save_manual_notes(db: &Connection, lesson_id: &str, text: &str) -> Result<()> {
    if text.len() > 256_000 {
        return Err("手动笔记过长".into());
    }
    let mut lesson = load(db, lesson_id)?;
    lesson["manual_notes"] = json!(text);
    save(db, &lesson)
}

pub fn save_manual_segment(
    db: &Connection,
    lesson_id: &str,
    asset_id: &str,
    segment_id: Option<&str>,
    start: f64,
    text: &str,
) -> Result<()> {
    if !start.is_finite() || start < 0.0 || start > 86_400.0 {
        return Err("录音时间无效".into());
    }
    let text = text.trim();
    if text.is_empty() || text.len() > 16_000 {
        return Err("请输入有效的转录内容".into());
    }

    let mut lesson = load(db, lesson_id)?;
    let has_audio = lesson["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|asset| asset["id"] == asset_id && asset["kind"] == "audio");
    if !has_audio {
        return Err("找不到该课堂录音".into());
    }
    let segments = &mut lesson["manual_transcripts"][asset_id];
    if segments.is_null() {
        *segments = json!([]);
    }
    let segments = segments.as_array_mut().ok_or("手动转录记录无效")?;
    if let Some(id) = segment_id {
        let entry = segments
            .iter_mut()
            .find(|entry| entry["id"] == id)
            .ok_or("找不到该手动转录片段")?;
        entry["start"] = json!(start);
        entry["text"] = json!(text);
    } else {
        segments.push(json!({"id":Uuid::new_v4().to_string(),"start":start,"text":text}));
    }
    save(db, &lesson)
}
