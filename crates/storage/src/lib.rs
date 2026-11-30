mod artifact;
mod gc;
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
pub use gc::{collect as collect_orphans, scan as scan_orphans, GcReport, Orphan};
pub use backup::{create_database_snapshot, restore_database_snapshot};

pub use library_backup::{backup_library, restore_library_backup};
pub use manual::{save_manual_notes, save_manual_segment};
pub use migrate::{
    ensure_library, last_completed_phase, migrate_library, sync_lesson, MigrationReport,
};
pub use queue::{next_queued_for_lane, next_queued_job, rank_job};
pub use schema::{configure, migrate_library_schema};
pub use source::{import_files, recover_source_imports, remove_lesson, restore_removed_lesson, verify_external_source, Sources};

pub use workflow::{
    fingerprint_reuses, read_fingerprint, write_fingerprint, FingerprintInputs, FingerprintModel,
    FingerprintPrompt, FingerprintWorker, Stage, StageFingerprint, Workflow,
};

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::path::Path;
type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
/// 读一节课。
///
/// 从 Schema 6 起走关系表：`assemble` 把它拼回原来的 JSON 形状。`legacy_json`
/// 仍然**写**（见 `save`），但不再**读**——它现在的用途是回滚依据，不是数据源。
///
/// 有一处必须回退：库里还没被迁移的课堂（`legacy_json IS NULL`）。升级到一半时
/// 表是空的，这时只能读 `data`，否则用户会看到自己的课全空了。
///
/// 判断依据是 `legacy_json` 而不是 `library_id`：前者由迁移在 Phase 4 填，
/// 与「这课的派生表已经建好」是同一件事。
pub fn load(db: &Connection, id: &str) -> Result<Value> {
    // 三种情况都走 `data`：
    // 1. 库还没升到 Schema 6（连 `legacy_json` 列都没有）；
    // 2. 这课还没被数据迁移过（`legacy_json` 为 NULL）；
    // 3. 这课根本不存在。
    //
    // 第 1 条不是理论情况：`save` 与 `load` 必须能在只建了 `lessons(id, data)`
    // 的老库和测试夹具上工作，否则任何未完成迁移的库都会打不开。
    let has_schema_6: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('lessons') WHERE name = 'legacy_json')",
            [],
            |row| row.get(0),
        )
        .map_err(err)?;

    let migrated: bool = has_schema_6
        && db
            .query_row(
                "SELECT legacy_json IS NOT NULL FROM lessons WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(err)?
            .unwrap_or(false);

    if migrated {
        return assemble::assemble(db, id).map(|(lesson, _)| lesson);
    }

    let raw: String = db
        .query_row("SELECT data FROM lessons WHERE id=?1", [id], |r| r.get(0))
        .map_err(err)?;
    serde_json::from_str(&raw).map_err(err)
}

/// 写一节课。**双写**。
///
/// - `lessons.data`：给回滚用。旧版本的应用读这一列；新版本不读，但仍然写，
///   这样任何一天决定回退，数据都在。
/// - 关系表：新读取路径的数据源，通过 `sync_lesson` 整课重写。
///
/// 顺序是先写 `data` 再同步表。同步失败会随事务一起回滚，所以两者不会分叉。
///
/// 代价：每次保存都要重写该课的派生行。实测最大的一节课（2490 段说话人）
/// 约 160ms。若将来变大到影响手感，改成增量同步——`sync_lesson` 的文档里
/// 写明了为什么现在是整课重写。
pub fn save(db: &Connection, lesson: &Value) -> Result<()> {
    db.execute("INSERT INTO lessons(id,data) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET data=excluded.data",params![lesson["id"].as_str(),lesson.to_string()]).map_err(err)?;
    migrate::sync_lesson(db, lesson)?;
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

#[cfg(test)]
mod round_trip {
    use super::*;
    use crate::{migrate, schema};
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("classroom-rt-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("临时目录");
        dir
    }

    /// 造一个已迁移的库：有 library、有 courses、有课的 data。
    fn migrated(root: &Path, lesson: &serde_json::Value) -> Connection {
        let mut db = Connection::open(root.join("classroom.db")).expect("库");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("schema");
        db.execute("INSERT INTO courses(name) VALUES(?1)", [lesson["course"].as_str().unwrap()])
            .expect("course");
        db.execute(
            "INSERT INTO lessons(id, data) VALUES(?1, ?2)",
            rusqlite::params![lesson["id"].as_str().unwrap(), lesson.to_string()],
        )
        .expect("lesson");
        migrate::migrate_library(&mut db, root, "测试库", false).expect("迁移");
        db
    }

    #[test]
    fn a_saved_lesson_reads_back_identically() {
        let root = scratch();
        let audio = root.join("assets/audio/L1/A1.mp3");
        fs::create_dir_all(audio.parent().unwrap()).unwrap();
        fs::write(&audio, vec![4u8; 16]).unwrap();
        use sha2::{Digest, Sha256};
        let sha = format!("{:x}", Sha256::digest(&[4u8; 16]));

        let mut lesson = json!({
            "id": "L1", "course": "Calc", "title": "导数", "date": "2026-11-24",
            "status": "完成", "active_step": null, "summary_version": 2,
            "summary_dirty": false, "archived_at": null,
            "llm_route": {"provider": "x", "model": "y", "reuse_console": false},
            "summary_created_at": "2026-11-24 11:56:06",
            "summary_sources": {"A1": 1},
            "edits": {}, "history": [],
            "assets": [{"id": "A1", "kind": "audio", "name": "a.mp3",
                        "path": audio.to_string_lossy(), "sha256": sha, "size": 16}],
            "approved_assets": ["A1"],
            "results": {
                "A1/asr": [{"start": 0.5, "end": 2.0, "text": "hi"}],
                "A1/cleanup": ["Hi."],
                "A1/speakers": [{"start": 0.5, "end": 1.0, "speaker": "S0"}],
                "A1/notes": [{"kind": "knowledge", "text": "要点"}],
                "A1/verify": {"status": "ok", "alternatives": {}},
                "A1/vision": [{"page": 1, "text": "page one"}]
            },
            "summary": [{"kind": "overview", "text": "总览", "schema_version": 2}],
            "runs": {"A1/notes": {"asr": "qwen", "duration_ms": 100,
                                  "llm": {"provider": "x", "model": "y"},
                                  "source_sha256": sha, "worker_version": "1.0.0"}}
        });

        let db = migrated(&root, &lesson);

        // 第一次读：走关系表（迁移已填好）。
        let first = load(&db, "L1").expect("读");

        // 改一个字段再保存。
        lesson["title"] = json!("导数（修订）");
        lesson["summary_dirty"] = json!(true);
        save(&db, &lesson).expect("保存");

        let second = load(&db, "L1").expect("再读");
        assert_eq!(second["title"], "导数（修订）", "保存后的改动应当读得到");
        assert_eq!(second["summary_dirty"], true);

        // 其余字段不该被 sync 弄丢。
        assert_eq!(second["assets"].as_array().unwrap().len(), 1);
        assert_eq!(second["results"]["A1/asr"].as_array().unwrap().len(), 1);
        assert_eq!(second["results"]["A1/speakers"].as_array().unwrap().len(), 1);
        assert_eq!(second["results"]["A1/notes"].as_array().unwrap().len(), 1);
        assert!(second["results"]["A1/verify"]["status"] == "ok");
        assert!(second["results"]["A1/vision"].is_array());
        assert_eq!(second["runs"]["A1/notes"]["worker_version"], "1.0.0");

        // data 也写了——回滚依据。
        let raw: String = db
            .query_row("SELECT data FROM lessons WHERE id='L1'", [], |r| r.get(0))
            .unwrap();
        assert!(raw.contains("导数（修订）"), "data 必须是最后保存的那份");

        // 第一次读的结果与原文一致（迁移阶段已验证，这里抽查关键字段）。
        assert_eq!(first["title"], "导数");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_unmigrated_lesson_still_reads_from_data() {
        let root = scratch();
        let mut db = Connection::open(root.join("classroom.db")).expect("库");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("schema");

        // 只写 data，不跑数据迁移——这就是新导入的课的样子。
        let lesson = json!({"id": "L1", "course": "C", "title": "新导入",
                            "assets": [], "approved_assets": [], "results": {},
                            "summary": [], "runs": {}});
        save(&db, &lesson).expect("保存");

        let loaded = load(&db, "L1").expect("读");
        assert_eq!(loaded["title"], "新导入", "未迁移的课必须能从 data 读出来");

        fs::remove_dir_all(&root).ok();
    }
}
