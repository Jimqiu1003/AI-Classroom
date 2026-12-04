mod artifact;
mod gc;
mod assemble;
mod attempt;
mod backup;
mod cache;
mod diagnose;
mod library_backup;
mod manual;
mod model_identity;
mod migrate;
mod queue;
mod schema;
mod schema_v5;
mod schema_v6;
mod schema_v7;
mod schema_v8;
mod schema_v10;
mod schema_v9;
mod search;
mod source;
mod subset;
mod workflow;

pub use artifact::{
    artifact_path, backfill_artifacts, mark_notes_dirty, publish_artifact, publish_notes,
    read_artifact, register_artifact, register_lesson_artifacts,
};
pub use attempt::{
    attempt_by_id, attempts_for_lesson, begin_attempt, begin_local_execution,
    converge_stale_attempts, converge_stale_executions, finish_attempt, finish_execution,
    latest_attempt_for_fingerprint, open_attempts, record_user_decision, request_fingerprint,
    unowned_attempts, unsettled_attempts, Admission, AttemptOutcome, CloudAdmission, CloudAttempt,
    CloudAttemptState, CloudBlock, CloudErrorClass, NewCloudRequest, CLOUD_STAGES,
};
pub use cache::{prune_stage_cache, read_stage_cache, stage_cache_key, write_stage_cache};
pub use diagnose::{diagnose_lesson, unindexed_artifacts};
pub use search::{search, Hit, Results, Strategy};
pub use assemble::{assemble, compare, coverage, verify_library, Coverage, Origin};
pub use gc::{collect as collect_orphans, scan as scan_orphans, GcReport, Orphan};
pub use backup::{copy_database_to, create_database_snapshot, restore_database_snapshot};

pub use library_backup::{backup_library, restore_library_backup};
pub use manual::{save_manual_notes, save_manual_segment};
pub use model_identity::{
    identity_from_dir, load_all as load_model_identities, load_identity as load_model_identity,
    save_identity as save_model_identity, IdentityState, ModelIdentity,
};
pub use migrate::{
    ensure_library, last_completed_phase, migrate_library, sync_lesson, MigrationReport,
};
pub use queue::{next_queued_for_lane, next_queued_job, rank_job};
pub use schema::{SCHEMA_VERSION, configure, migrate_library_schema};
// 读取路径开关：Phase 11 要求可随时切回 JSON。
pub use source::{import_files, recover_source_imports, remove_lesson, restore_removed_lesson, verify_external_source, Sources};
pub use subset::{export_library_subset, subset_is_sound, subset_lesson_count, SubsetReport};

pub use workflow::{
    fingerprint_reuses, read_fingerprint, runs_on_provider, write_fingerprint, CloudPlan,
    FingerprintInputs, FingerprintModel, FingerprintPrompt, FingerprintWorker, Stage,
    StageFingerprint, Workflow,
};

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use std::path::{Path, PathBuf};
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
/// 读取路径。由 `app_settings.migration.read_from` 控制，可随时切回。
///
/// 迁移文档 Phase 11 明确要求这是**特性开关**而不是硬编码：切换读取路径是整个
/// 迁移最大的风险点，出问题时必须能一条设置改回去，而不是发一个新版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadMode {
    /// 读 `lessons.data`（v4 行为）。
    Json,
    /// 从关系表拼装（Schema 6 之后的默认）。
    Relational,
}

/// 当前读取模式。未设置时用 `Relational`——新库本来就只有关系形态。
pub fn read_mode(db: &Connection) -> ReadMode {
    let value: Option<String> = db
        .query_row(
            "SELECT value FROM app_settings WHERE key = 'migration.read_from'",
            [],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten();
    match value.as_deref() {
        Some("json") => ReadMode::Json,
        _ => ReadMode::Relational,
    }
}

/// 切换读取路径。写进 `app_settings`，下次 `load` 立即生效。
pub fn set_read_mode(db: &Connection, mode: ReadMode) -> Result<()> {
    let value = match mode {
        ReadMode::Json => "json",
        ReadMode::Relational => "relational",
    };
    db.execute(
        "INSERT INTO app_settings(key, value) VALUES('migration.read_from', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [value],
    )
    .map_err(err)?;
    Ok(())
}

/// 读一条应用设置。缺失、表不存在、值非法都返回 `None`。
///
/// `app_settings` 是 Schema 5 才有的表，老库上查它会失败——那些调用点要的是
/// "没有设置"这个答案，不是错误。
pub fn setting(db: &Connection, key: &str) -> Option<String> {
    db.query_row("SELECT value FROM app_settings WHERE key = ?1", [key], |row| {
        row.get(0)
    })
    .optional()
    .ok()
    .flatten()
}

/// 写一条应用设置。
pub fn set_setting(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT INTO app_settings(key, value) VALUES(?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )
    .map_err(err)?;
    Ok(())
}

/// 模型库的位置。
///
/// `storage.models.root` 有值时以它为准，否则用 `default`（`app_local_data_dir()/models`）。
///
/// 为什么必须可配：权重是 10 GB 级别的数据，用户通常会把它放在非系统盘。本机就是
/// 这样——14.5 GB 在 D 盘，而 `app_local_data_dir()` 在 C 盘。默认值对这台机器是
/// 错的，而"把 14.5 GB 复制到系统盘"不是修法。
///
/// 值为空字符串等同于未设置——那是一个用户能想到的"取消"写法。
pub fn model_root(db: &Connection, default: &Path) -> PathBuf {
    match setting(db, "storage.models.root").as_deref().map(str::trim) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => default.to_owned(),
    }
}

pub fn load(db: &Connection, id: &str) -> Result<Value> {
    // 特性开关优先：显式要求读 JSON 时，无论表里有什么都读 data。
    if read_mode(db) == ReadMode::Json {
        let raw: String = db
            .query_row("SELECT data FROM lessons WHERE id=?1", [id], |r| r.get(0))
            .map_err(err)?;
        return serde_json::from_str(&raw).map_err(err);
    }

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
/// 约 28ms，整个保存在一个事务里。若将来变大到影响手感，改成增量同步——
/// `sync_lesson` 的文档里写明了为什么现在是整课重写。
pub fn save(db: &Connection, lesson: &Value) -> Result<()> {
    let tx = db.unchecked_transaction().map_err(err)?;
    write_lesson(&tx, lesson)?;
    tx.commit().map_err(err)
}

/// 写一节课的两半，**调用方负责事务**。
///
/// `save` 只是它外面包了一层事务。分开的理由很实际：`import_files` 已经在一个
/// 跨"写入-发布-清理意图"的事务里，那里再调 `save` 会得到
/// "cannot start a transaction within a transaction"。
pub fn write_lesson(db: &Connection, lesson: &Value) -> Result<()> {
    let text = lesson.to_string();
    // 先只写 `data`。`legacy_json` 要等关系表**确实写成功**之后再设——它是
    // 「这节已经搬进关系表」的标记，`load` 见到它有值就走关系表。
    //
    // 第一版这里把两列一起写，于是当 `sync_lesson` 因为库还没认领这节而跳过时，
    // `legacy_json` 有值、关系表却是空的：`load` 走进空表，用户看到一节没有素材、
    // 没有笔记的课。标记必须在事实之后才立。
    db.execute(
        "INSERT INTO lessons(id,data) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET data=excluded.data",
        params![lesson["id"].as_str(), text],
    )
    .map_err(err)?;

    if !migrate::sync_lesson(db, lesson)? {
        // 关系表没写（这节还不属于任何库）。`data` 是唯一事实，读路径会回退。
        return Ok(());
    }

    let has_legacy_column: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('lessons') WHERE name = 'legacy_json')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if has_legacy_column {
        db.execute(
            "UPDATE lessons SET legacy_json = ?2 WHERE id = ?1",
            params![lesson["id"].as_str(), text],
        )
        .map_err(err)?;
    }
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

#[cfg(test)]
mod read_mode {
    use super::*;
    use crate::{migrate, schema};
    use serde_json::json;
    use std::fs;

    /// 特性开关必须真的能切回 JSON 读取——这是 Phase 11 的验收条件。
    #[test]
    fn switching_to_json_reads_data_even_when_the_tables_are_complete() {
        let root = std::env::temp_dir().join(format!("readmode-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let mut db = Connection::open(root.join("c.db")).unwrap();
        schema::configure(&db).unwrap();
        schema::migrate_library_schema(&mut db, None).unwrap();
        db.execute("INSERT INTO courses(name) VALUES('C')", []).unwrap();
        db.execute(
            "INSERT INTO lessons(id, data) VALUES('L1', ?1)",
            [json!({"id":"L1","course":"C","title":"表里的标题",
                    "assets":[],"approved_assets":[],"results":{},
                    "summary":[],"runs":{}})
            .to_string()],
        )
        .unwrap();
        migrate::migrate_library(&mut db, &root, "库", false).unwrap();

        // 默认走关系表。
        assert_eq!(read_mode(&db), ReadMode::Relational);
        assert_eq!(load(&db, "L1").unwrap()["title"], "表里的标题");

        // 把 data 改成一个只存在于 JSON 的标记——如果还读表，就看不到它。
        db.execute(
            "UPDATE lessons SET data = ?2 WHERE id = 'L1'",
            rusqlite::params![
                "",
                json!({"id":"L1","course":"C","title":"只在 data 里"}).to_string()
            ],
        )
        .unwrap();

        set_read_mode(&db, ReadMode::Json).unwrap();
        assert_eq!(read_mode(&db), ReadMode::Json);
        assert_eq!(
            load(&db, "L1").unwrap()["title"],
            "只在 data 里",
            "开关设为 json 后必须读 data"
        );

        // 切回来。
        set_read_mode(&db, ReadMode::Relational).unwrap();
        assert_eq!(load(&db, "L1").unwrap()["title"], "表里的标题");

        fs::remove_dir_all(&root).ok();
    }

#[cfg(test)]
mod save_atomicity {
    use super::*;
    use crate::schema;
    use rusqlite::Connection;
    use serde_json::json;
    use uuid::Uuid;

    fn migrated() -> Connection {
        let mut db = Connection::open_in_memory().expect("打开");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("schema");
        db.execute("INSERT INTO libraries(id,name,root_path) VALUES('lib','L','C:/lib')", [])
            .unwrap();
        db
    }

    /// `save` 的文档说「同步失败会随事务一起回滚，所以两者不会分叉」。
    ///
    /// 这句话要么是真的，要么注释在骗人。做法是构造一个 `data` 写得进、关系表写不进的
    /// 课，然后看 `data` 到底有没有留下——留下就意味着分叉：读路径会读到关系表里的旧值，
    /// 而回滚路径（`data`）读到新值，两条路给出不同的课堂。
    #[test]
    fn a_failed_sync_does_not_leave_the_json_behind() {
        let db = migrated();
        let id = format!("lesson-{}", Uuid::new_v4());

        // 先存一个正常版本，作为"旧数据"。
        //
        // 必须先认领归属：`sync_lesson` 见到 `library_id` 为空就提前返回（Expand 阶段的
        // 正常状态），那样它什么也不写，也就谈不上失败。第一次写这个测试时正踩在这里——
        // 断言 `outcome.is_err()` 得到的却是 Ok，因为 `sync_lesson` 根本没走进去。
        let good = json!({"id": id, "title": "before", "assets": [], "notes": {}});
        save(&db, &good).expect("首次保存");
        db.execute("UPDATE lessons SET library_id = 'lib' WHERE id = ?1", [&id])
            .unwrap();

        // 让 sync 确定失败：删掉它要写的一张表。`data` 那一句在此之前就已经执行过了，
        // 所以这是一个干净的"第一句成功、第二句失败"的场景。
        db.execute("DROP TABLE lesson_assets", []).unwrap();

        let broken = json!({"id": id, "title": "after", "assets": [], "notes": {}});
        let outcome = save(&db, &broken);
        assert!(outcome.is_err(), "sync 失败必须让 save 报错");

        // 文档承诺的是整次保存回滚。若 `data` 还写着 "after"，读路径（关系表）与
        // 回滚路径（`data`）就分叉了：用户看到的是旧标题，回滚回去却是新标题。
        let stored: String = db
            .query_row("SELECT data FROM lessons WHERE id = ?1", [&id], |row| row.get(0))
            .expect("读回");
        let parsed: serde_json::Value = serde_json::from_str(&stored).unwrap();
        assert_eq!(
            parsed["title"], "before",
            "同步失败时 `data` 必须回滚，否则读路径与回滚路径分叉"
        );
    }
}


#[cfg(test)]
mod model_root {
    use super::*;
    use crate::schema;
    use uuid::Uuid;

    fn migrated() -> Connection {
        let mut db = Connection::open_in_memory().expect("打开");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("schema");
        db
    }

    /// 未配置时用默认值。`app_local_data_dir()/models` 对多数机器是对的。
    #[test]
    fn an_unset_model_root_uses_the_default() {
        let db = migrated();
        let default = PathBuf::from("C:/app/models");
        assert_eq!(model_root(&db, &default), default);
    }

    /// 配了就听配置的。这台机器的 14.5 GB 在 D 盘，默认值对它是错的。
    #[test]
    fn a_configured_model_root_wins() {
        let db = migrated();
        set_setting(&db, "storage.models.root", "D:/weights").unwrap();
        assert_eq!(model_root(&db, Path::new("C:/app/models")), PathBuf::from("D:/weights"));
    }

    /// 空串等同于未设置——那是用户能想到的"取消"写法。
    #[test]
    fn an_empty_model_root_falls_back_to_the_default() {
        let db = migrated();
        set_setting(&db, "storage.models.root", "   ").unwrap();
        let default = PathBuf::from("C:/app/models");
        assert_eq!(model_root(&db, &default), default);
    }

    /// 老库没有 `app_settings` 表：读设置必须返回 None，不能报错。
    /// 否则打开一个 Schema 4 的库会直接失败。
    #[test]
    fn a_library_without_the_settings_table_still_opens() {
        let db = Connection::open_in_memory().unwrap();
        db.execute("CREATE TABLE lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL)", [])
            .unwrap();
        let default = PathBuf::from("C:/app/models");
        assert_eq!(model_root(&db, &default), default);
        assert!(setting(&db, "storage.models.root").is_none());
    }

    /// 设置能写能读，且重复写不产生第二行。
    #[test]
    fn a_setting_round_trips_and_does_not_duplicate() {
        let db = migrated();
        set_setting(&db, "storage.models.root", "D:/a").unwrap();
        set_setting(&db, "storage.models.root", "D:/b").unwrap();
        assert_eq!(setting(&db, "storage.models.root").as_deref(), Some("D:/b"));
        let rows: i64 = db
            .query_row(
                "SELECT count(*) FROM app_settings WHERE key = 'storage.models.root'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1);
        let _ = Uuid::new_v4();
    }
}

}
