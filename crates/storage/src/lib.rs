mod artifact;
mod assemble;
mod attempt;
mod backup;
mod cache;
mod library_backup;
mod manual;
mod migrate;
mod queue;
mod schema;
mod schema_v5;
mod schema_v6;
mod source;
mod workflow;

pub use artifact::{mark_notes_dirty, publish_artifact, publish_notes, read_artifact};
pub use attempt::{
    attempt_by_id, begin_attempt, converge_stale_attempts, finish_attempt,
    latest_attempt_for_fingerprint, open_attempts, record_user_decision, request_fingerprint,
    unsettled_attempts, AttemptOutcome, CloudAttempt, CloudAttemptState, CloudErrorClass,
    NewAttempt, CLOUD_STAGES,
};
pub use cache::{prune_stage_cache, read_stage_cache, stage_cache_key, write_stage_cache};
pub use assemble::{assemble, compare, coverage, verify_library, Coverage, Origin};
pub use backup::{create_database_snapshot, restore_database_snapshot};

pub use library_backup::{backup_library, restore_library_backup};
pub use manual::{save_manual_notes, save_manual_segment};
pub use migrate::{last_completed_phase, migrate_library, MigrationReport};
pub use queue::{next_queued_for_lane, next_queued_job, rank_job};
pub use schema::{configure, migrate_library_schema};
pub use source::{import_files, recover_source_imports, remove_lesson, restore_removed_lesson, verify_external_source, Sources};

pub use workflow::{
    fingerprint_reuses, read_fingerprint, write_fingerprint, FingerprintInputs, FingerprintModel,
    FingerprintPrompt, FingerprintWorker, Stage, StageFingerprint, Workflow,
};

use rusqlite::{params, Connection};
use serde_json::Value;
use std::path::Path;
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
pub fn kind(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "wav" | "mp3" | "m4a" => Some("audio"),
        "pdf" | "pptx" => Some("slides"),
        "jpg" | "jpeg" | "png" | "heic" => Some("images"),
        _ => None,
    }
}
