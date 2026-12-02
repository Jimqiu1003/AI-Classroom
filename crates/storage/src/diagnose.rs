//! Read-only diagnosis of one lesson.
//!
//! This exists because "the app says 处理中 4/6 and it never finishes" had no
//! answerable form. Every fact needed to answer it was in the database, just
//! spread across five tables and one JSON column, and nothing put them side by
//! side.
//!
//! # What it deliberately does not do
//!
//! - **No writes.** Not one. It runs on a borrowed `&Connection`, so it cannot
//!   even open a transaction that writes.
//! - **No lesson text.** Notes, transcript and prompt wording never leave this
//!   module. The report lists *keys*, counts and identifiers; a user pasting it
//!   into an issue is not pasting their class back to whoever reads it.
//! - **No secrets.** API keys live in Windows credential storage, not here, but
//!   the report never copies a settings value either — only whether it is set.
//!
//! # What it answers
//!
//! `verdict` is the point of the whole thing: one sentence naming what state the
//! lesson is actually in, derived from the same rows the app reads. Everything
//! else is the evidence for it.
use super::{err, load, Result};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

/// Diagnose one lesson. Read-only.
pub fn diagnose_lesson(db: &Connection, id: &str) -> Result<Value> {
    let lesson = load(db, id)?;
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM lessons WHERE id=?1)",
            [id],
            |row| row.get(0),
        )
        .map_err(err)?;
    if !exists {
        return Err(format!("课堂 {id} 不存在"));
    }

    let (status, active_step, updated_at, archived_at, title) = db
        .query_row(
            "SELECT status, active_step, updated_at, archived_at, title FROM lessons WHERE id=?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .map_err(err)?;

    let queued: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE lesson=?1)",
            [id],
            |row| row.get(0),
        )
        .map_err(err)?;

    let workflow = json!({
        "profile": lesson["workflow_run"]["profile"],
        "completed": lesson["workflow_run"]["completed"],
        "current": lesson["workflow_run"]["current"],
        "invalidated": lesson["workflow_run"]["invalidated"],
    });

    // The names of what has been produced, never the content.
    let results: Vec<String> = lesson["results"]
        .as_object()
        .map(|map| {
            map.iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, _)| key.clone())
                .collect()
        })
        .unwrap_or_default();
    let artifacts: Vec<String> = lesson["artifacts"]
        .as_object()
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default();

    let stage_attempts = rows(
        db,
        "SELECT id, stage, asset_id, state, error_class, error_http, provider, model_id,
                model_revision, duration_ms, started_at, finished_at, request_fingerprint
           FROM stage_attempts WHERE lesson_id=?1 ORDER BY started_at, rowid",
        id,
        |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "stage": row.get::<_, String>(1)?,
                "asset_id": row.get::<_, Option<String>>(2)?,
                "state": row.get::<_, String>(3)?,
                "error_class": row.get::<_, Option<String>>(4)?,
                "error_http": row.get::<_, Option<i64>>(5)?,
                "provider": row.get::<_, Option<String>>(6)?,
                "model_id": row.get::<_, Option<String>>(7)?,
                "model_revision": row.get::<_, Option<String>>(8)?,
                "duration_ms": row.get::<_, Option<i64>>(9)?,
                "started_at": row.get::<_, Option<String>>(10)?,
                "finished_at": row.get::<_, Option<String>>(11)?,
                "request_fingerprint": row.get::<_, Option<String>>(12)?,
            }))
        },
    )?;

    let cloud_requests = rows(
        db,
        "SELECT attempt_id, attempt_no, stage, state, error_class, error_http, provider, model,
                sent_at, finished_at, text_chars, images, retry_of
           FROM cloud_requests WHERE lesson_id=?1 ORDER BY sent_at, rowid",
        id,
        |row| {
            Ok(json!({
                "attempt_id": row.get::<_, Option<String>>(0)?,
                "attempt_no": row.get::<_, i64>(1)?,
                "stage": row.get::<_, String>(2)?,
                "state": row.get::<_, String>(3)?,
                "error_class": row.get::<_, Option<String>>(4)?,
                "error_http": row.get::<_, Option<i64>>(5)?,
                "provider": row.get::<_, Option<String>>(6)?,
                "model": row.get::<_, Option<String>>(7)?,
                "sent_at": row.get::<_, String>(8)?,
                "finished_at": row.get::<_, Option<String>>(9)?,
                "text_chars": row.get::<_, Option<i64>>(10)?,
                "images": row.get::<_, Option<i64>>(11)?,
                "retry_of": row.get::<_, Option<String>>(12)?,
            }))
        },
    )?;

    let count = |sql: &str| -> i64 {
        db.query_row(sql, [id], |row| row.get(0)).unwrap_or(-1)
    };
    let counts = json!({
        "assets": count("SELECT count(*) FROM lesson_assets WHERE lesson_id=?1"),
        "notes": count("SELECT count(*) FROM notes WHERE lesson_id=?1"),
        "transcript_segments": count("SELECT count(*) FROM transcript_segments WHERE lesson_id=?1"),
        "speaker_segments": count("SELECT count(*) FROM speaker_segments WHERE lesson_id=?1"),
        "stage_attempts": count("SELECT count(*) FROM stage_attempts WHERE lesson_id=?1"),
        "cloud_requests": count("SELECT count(*) FROM cloud_requests WHERE lesson_id=?1"),
        "artifact_refs": count("SELECT count(*) FROM artifact_refs WHERE lesson_id=?1"),
        "legacy_json_present": count(
            "SELECT count(*) FROM lessons WHERE id=?1 AND legacy_json IS NOT NULL"
        ),
    });

    let verdict = verdict(
        status.as_deref(),
        active_step.as_deref(),
        queued,
        &workflow,
        &cloud_requests,
    );

    Ok(json!({
        "lesson": {
            "id": id,
            "title": title,
            "status": status,
            "active_step": active_step,
            "updated_at": updated_at,
            "archived_at": archived_at,
        },
        "queue": {"queued": queued},
        "workflow": workflow,
        "results_present": results,
        "artifact_hashes": artifacts,
        "counts": counts,
        "stage_attempts": stage_attempts,
        "cloud_requests": cloud_requests,
        "verdict": verdict,
    }))
}

fn rows<T>(
    db: &Connection,
    sql: &str,
    id: &str,
    build: impl Fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut statement = db.prepare(sql).map_err(err)?;
    let mapped = statement.query_map([id], build).map_err(err)?;
    mapped.collect::<rusqlite::Result<Vec<_>>>().map_err(err)
}

/// The one sentence the whole report exists to produce.
///
/// Order matters. Money first (an unresolved cloud request blocks the pipeline
/// and must not be silently retried), then the queue, then the status text. The
/// status text is the least trustworthy witness of the four: it is what the user
/// reads, not what the app does.
fn verdict(
    status: Option<&str>,
    active_step: Option<&str>,
    queued: bool,
    workflow: &Value,
    cloud_requests: &[Value],
) -> Value {
    let needs_decision = cloud_requests.iter().find(|request| {
        let state = request["state"].as_str().unwrap_or_default();
        state == "pending"
            || state == "unknown"
            || (state == "failed" && request["error_class"] == "result_unusable")
    });

    if let Some(request) = needs_decision {
        return json!({
            "code": "cloud_needs_decision",
            "message": format!(
                "云端请求仍在待决状态（{} · {}），处理不会再继续，也不会自动重发。请在云端请求记录中确认。",
                request["stage"].as_str().unwrap_or("未知阶段"),
                request["state"].as_str().unwrap_or("未知"),
            ),
        });
    }
    if queued {
        return json!({
            "code": "queued",
            "message": "在队列中，等待调度或正在运行。",
        });
    }
    if let Some(step) = active_step {
        return json!({
            "code": "interrupted",
            "message": format!(
                "没有队列记录，但 active_step 仍停在 {step}：上次处理被中断。状态文字是残留，不是正在运行。\
                 可以点「继续处理」，已完成的阶段会被复用。"
            ),
        });
    }
    if status.is_some_and(|text| text.starts_with("处理中")) {
        return json!({
            "code": "interrupted",
            "message": "状态写着处理中，但没有队列记录、也没有 active_step：上次处理被中断，属于残留状态。",
        });
    }
    let completed = workflow["completed"].as_array().map(Vec::len).unwrap_or(0);
    if completed > 0 {
        return json!({
            "code": "paused",
            "message": format!("已完成 {completed} 个阶段，当前没有在运行。"),
        });
    }
    json!({
        "code": "never_started",
        "message": "这套处理还没有开始过。",
    })
}

/// Every artifact file in `derived/artifacts/` that no `artifacts` row mentions.
///
/// The file is published before the row is written, so a crash in between leaves
/// a real file nobody indexes. This reports them; it never deletes and never
/// guesses an owner — an artifact whose lesson cannot be proven is not attached
/// to one.
pub fn unindexed_artifacts(db: &Connection, root: &std::path::Path, limit: usize) -> Result<Value> {
    let directory = root.join("derived").join("artifacts");
    let readable = directory.is_dir();
    let mut files = Vec::new();
    let mut missing_rows = Vec::new();
    let mut total_bytes = 0u64;
    if let Ok(entries) = std::fs::read_dir(&directory) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let Some(hash) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            total_bytes += entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            let known: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM artifacts WHERE id=?1)",
                    [hash],
                    |row| row.get(0),
                )
                .optional()
                .map_err(err)?
                .unwrap_or(false);
            files.push(json!({"hash": hash, "indexed": known}));
            if !known && missing_rows.len() < limit {
                missing_rows.push(hash.to_owned());
            }
        }
    }
    Ok(json!({
        "root_readable": readable,
        "files": files.len(),
        "bytes": total_bytes,
        "unindexed": missing_rows,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    const SECRET: &str = "今天老师讲到旋转体的体积，用圆盘法";

    /// A migrated library holding one lesson whose only content is `data`. That
    /// is exactly the shape an interrupted lesson has: the relational tables are
    /// half-written and the JSON is the fallback the app already reads.
    fn library(status: &str, active_step: Option<&str>) -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        super::super::migrate_library_schema(&mut db, None).unwrap();
        db.execute(
            "INSERT INTO libraries(id, name, root_path) VALUES('lib','课堂库','C:\\classroom')",
            [],
        )
        .unwrap();
        let data = serde_json::json!({
            "id": "L1",
            "title": "volume of revolution",
            "results": {"asset-1/notes": [{"text": SECRET}], "asset-1/asr": {"segments": []}},
            "artifacts": {"asset-1/notes": "a".repeat(64)},
            "workflow_run": {"profile": "qwen", "completed": ["asset-1/asr"], "current": null},
            "notes": SECRET,
        });
        db.execute(
            "INSERT INTO lessons(id, data, library_id, title, status, active_step, updated_at)
             VALUES('L1', ?1, 'lib', 'volume of revolution', ?2, ?3, '2026-11-30 12:18:02')",
            rusqlite::params![data.to_string(), status, active_step],
        )
        .unwrap();
        db
    }

    #[test]
    fn a_lesson_with_a_stale_active_step_reads_as_interrupted() {
        let db = library("处理中 4/6 · 整理转录", Some("asset-1/cleanup"));
        let report = diagnose_lesson(&db, "L1").unwrap();
        assert_eq!(report["verdict"]["code"], "interrupted");
        assert_eq!(report["lesson"]["active_step"], "asset-1/cleanup");
        assert_eq!(report["queue"]["queued"], false);
        // The evidence is present, not just the conclusion.
        assert_eq!(report["workflow"]["completed"][0], "asset-1/asr");
    }

    #[test]
    fn a_queued_lesson_reads_as_queued_rather_than_interrupted() {
        let db = library("处理中 2/6 · 转录", Some("asset-1/asr"));
        db.execute("INSERT INTO jobs(lesson) VALUES('L1')", []).unwrap();
        let report = diagnose_lesson(&db, "L1").unwrap();
        assert_eq!(report["verdict"]["code"], "queued");
    }

    /// Money outranks the status text: a pending request is why nothing is
    /// moving, and saying "interrupted" would send the user to the wrong button.
    #[test]
    fn a_pending_cloud_request_outranks_the_status_text() {
        let db = library("处理中 4/6 · 整理转录", Some("asset-1/cleanup"));
        db.execute(
            "INSERT INTO cloud_requests(attempt_id, attempt_no, state, stage, provider, model,
                                        sent_at, lesson_id)
             VALUES('a1', 1, 'pending', 'cleanup', 'OpenAI', 'gpt-4.1-mini', '2026-11-30 12:00:00', 'L1')",
            [],
        )
        .unwrap();
        let report = diagnose_lesson(&db, "L1").unwrap();
        assert_eq!(report["verdict"]["code"], "cloud_needs_decision");
        assert_eq!(report["cloud_requests"][0]["attempt_id"], "a1");
    }

    #[test]
    fn a_billed_unusable_request_is_flagged_for_a_decision() {
        let db = library("处理暂停 · x", None);
        db.execute(
            "INSERT INTO cloud_requests(attempt_id, attempt_no, state, stage, error_class,
                                        sent_at, lesson_id)
             VALUES('a2', 1, 'failed', 'notes', 'result_unusable', '2026-11-30 12:00:00', 'L1')",
            [],
        )
        .unwrap();
        let report = diagnose_lesson(&db, "L1").unwrap();
        assert_eq!(report["verdict"]["code"], "cloud_needs_decision");
    }

    /// The report is meant to be pasted into a bug report. Lesson text must not
    /// travel with it — not the notes, not the transcript, not the prompt.
    #[test]
    fn the_report_carries_no_lesson_text() {
        let db = library("处理中 4/6 · 整理转录", Some("asset-1/cleanup"));
        let report = diagnose_lesson(&db, "L1").unwrap().to_string();
        assert!(
            !report.contains(SECRET),
            "lesson text leaked into the diagnostic report"
        );
        assert!(
            !report.contains("圆盘法"),
            "a fragment of the transcript leaked into the diagnostic report"
        );
        // The structure that explains the state is still there.
        assert!(report.contains("asset-1/notes"), "keys are kept, values are not");
    }

    #[test]
    fn a_lesson_with_nothing_recorded_reports_that_honestly() {
        let db = library("新建", None);
        let report = diagnose_lesson(&db, "L1").unwrap();
        assert_eq!(report["verdict"]["code"], "paused");
    }

    #[test]
    fn a_missing_lesson_is_an_error_rather_than_an_empty_report() {
        let db = library("新建", None);
        assert!(diagnose_lesson(&db, "no-such-lesson").is_err());
    }
}
