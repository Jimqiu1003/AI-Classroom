//! Durable cloud-attempt ledger: schema v4 migration, state machine and gates.
use classroom_storage::{
    attempt_by_id, begin_attempt, begin_local_execution, converge_stale_attempts,
    converge_stale_executions, finish_attempt, finish_execution,
    latest_attempt_for_fingerprint, migrate_library_schema, open_attempts, record_user_decision,
    request_fingerprint, unsettled_attempts, Admission, AttemptOutcome, CloudAdmission,
    CloudAttemptState, CloudBlock, CloudErrorClass, NewCloudRequest,
};
use rusqlite::Connection;
use std::{fs, path::PathBuf};
use uuid::Uuid;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("classroom-attempt-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn version(db: &Connection) -> u32 {
    db.pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

fn columns(db: &Connection) -> Vec<String> {
    let mut statement = db.prepare("SELECT name FROM pragma_table_info('cloud_requests')").unwrap();
    let rows = statement.query_map([], |row| row.get(0)).unwrap();
    rows.collect::<rusqlite::Result<Vec<String>>>().unwrap()
}

/// The v3 table set, minus the two legacy ledger rows. Split out because the
/// crash and race tests open the same database from a file, and the migration
/// expects a v3 shape to already exist — an empty file is not a v3 library.
const VERSION_THREE_DDL: &str = "PRAGMA user_version = 3;
     CREATE TABLE lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL);
     CREATE TABLE courses(name TEXT PRIMARY KEY);
     CREATE TABLE jobs(lesson TEXT PRIMARY KEY);
     CREATE TABLE source_imports(batch TEXT, lesson TEXT, asset TEXT PRIMARY KEY, extension TEXT);
     CREATE TABLE removed_lessons(id TEXT PRIMARY KEY, data TEXT, removed_at TEXT);
     CREATE TABLE job_queue_order(lesson TEXT PRIMARY KEY, priority INTEGER, queued_at INTEGER);
     CREATE TABLE cloud_requests(
         sent_at TEXT DEFAULT CURRENT_TIMESTAMP, model TEXT, usage TEXT,
         text_chars INTEGER, images INTEGER);";

/// A v3 library: the five-column ledger plus two rows that predate attempts.
fn version_three() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(VERSION_THREE_DDL).unwrap();
    db.execute_batch(
        "INSERT INTO cloud_requests(model, usage, text_chars, images)
             VALUES('gpt-4.1-mini', '{\"total_tokens\":12}', 900, 0);
         INSERT INTO cloud_requests(model, usage, text_chars, images)
             VALUES('deepseek-chat', '{}', 40, 1);",
    )
    .unwrap();
    db
}

/// The same library on disk, so two connections can contend for it.
fn version_three_at(path: &std::path::Path) -> Connection {
    let db = Connection::open(path).unwrap();
    db.execute_batch(VERSION_THREE_DDL).unwrap();
    db
}

fn empty_library() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL);")
        .unwrap();
    db
}

fn new_attempt<'a>(fingerprint: &'a str) -> NewCloudRequest<'a> {
    NewCloudRequest {
        stage: "tutor",
        provider: "OpenAI",
        model: "gpt-4.1-mini",
        fingerprint,
        text_chars: 120,
        images: false,
        lesson_id: Some("lesson-1"),
        asset_id: Some("asset-1"),
        source_sha: None,
    }
}

/// Record a request and hand back its admission. Panics when the gate refuses,
/// which is what most tests want: they are arranging history, not testing gates.
fn send(db: &mut Connection, fingerprint: &str) -> Admission {
    match begin_attempt(db, &new_attempt(fingerprint)).unwrap() {
        CloudAdmission::Allowed(admission) => admission,
        CloudAdmission::Blocked { reason, .. } => panic!("unexpectedly blocked: {reason:?}"),
    }
}

fn block_of(db: &mut Connection, fingerprint: &str) -> (CloudBlock, String) {
    match begin_attempt(db, &new_attempt(fingerprint)).unwrap() {
        CloudAdmission::Blocked { reason, previous } => (
            reason,
            previous.attempt_id.expect("a blocked row always has an id"),
        ),
        CloudAdmission::Allowed(admission) => panic!("gate allowed {}", admission.attempt_id),
    }
}

fn settled(state: CloudAttemptState) -> AttemptOutcome {
    AttemptOutcome {
        state,
        model: Some("gpt-4.1-mini".into()),
        usage_json: Some("{\"total_tokens\":9}".into()),
        error_class: if state == CloudAttemptState::Succeeded {
            None
        } else {
            Some(CloudErrorClass::Rejected)
        },
        error_http: if state == CloudAttemptState::Failed {
            Some(401)
        } else {
            None
        },
    }
}

const MIGRATED_COLUMNS: [&str; 17] = [
    "sent_at",
    "model",
    "usage",
    "text_chars",
    "images",
    "attempt_id",
    "retry_of",
    "attempt_no",
    "state",
    "stage",
    "provider",
    "request_fingerprint",
    "error_class",
    "error_http",
    "finished_at",
    // Schema 9: which lesson and asset the money was spent on.
    "lesson_id",
    "asset_id",
];

#[test]
fn only_a_request_that_never_left_may_be_resent() {
    for class in CloudErrorClass::ALL {
        assert_eq!(class.safe_to_resend(), class == CloudErrorClass::PreSend);
        let expected = if matches!(class, CloudErrorClass::Ambiguous | CloudErrorClass::WorkerLost)
        {
            CloudAttemptState::Unknown
        } else {
            CloudAttemptState::Failed
        };
        assert_eq!(class.terminal_state(), expected, "{class:?}");
    }
}

#[test]
fn every_state_and_class_round_trips_through_its_wire_name() {
    for state in CloudAttemptState::ALL {
        assert_eq!(CloudAttemptState::parse(state.as_str()), Some(state));
    }
    for class in CloudErrorClass::ALL {
        assert_eq!(CloudErrorClass::parse(class.as_str()), Some(class));
    }
    // An unknown value must never be read as a settled state.
    assert_eq!(CloudAttemptState::parse("retrying"), None);
    assert_eq!(CloudErrorClass::parse(""), None);
    assert!(CloudAttemptState::Pending.is_open());
    assert!(CloudAttemptState::Unknown.needs_user_decision());
    assert!(!CloudAttemptState::Succeeded.is_open());
}

#[test]
fn a_fingerprint_separates_fields_and_notices_an_attached_image() {
    let base = request_fingerprint("tutor", "OpenAI", "m", "ab", "c", None);
    assert_eq!(
        base,
        request_fingerprint("tutor", "OpenAI", "m", "ab", "c", None)
    );
    // Length prefixes, not separators: no other field split may hash alike.
    assert_ne!(
        base,
        request_fingerprint("tutor", "OpenAI", "m", "a", "bc", None)
    );
    assert_ne!(
        base,
        request_fingerprint("tutor", "OpenAI", "m", "ab", "c", Some("s"))
    );
    assert_ne!(
        base,
        request_fingerprint("notes", "OpenAI", "m", "ab", "c", None)
    );
    assert_ne!(
        base,
        request_fingerprint("tutor", "OpenAI", "m2", "ab", "c", None)
    );
    assert_eq!(base.len(), 64);
}

#[test]
fn a_version_three_library_reaches_the_current_schema_and_keeps_its_history_marked_succeeded() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    // A second call is a no-op, not a second migration.
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();

    // v3 的老库会一路升到当前版本，中途经过 v4 的 15 列改造。
    assert_eq!(version(&db), classroom_storage::SCHEMA_VERSION);
    assert_eq!(columns(&db), MIGRATED_COLUMNS);
    let rows: Vec<(Option<String>, i64, String, String, Option<String>)> = db
        .prepare("SELECT attempt_id, attempt_no, state, stage, provider FROM cloud_requests ORDER BY rowid")
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(rows.len(), 2);
    for (attempt_id, attempt_no, state, stage, provider) in rows {
        assert!(attempt_id.is_none(), "a pre-v4 row must not invent an identifier");
        assert_eq!(attempt_no, 1);
        assert_eq!(state, "succeeded", "v4 only inserted after a provider answered");
        assert_eq!(stage, "tutor");
        assert!(provider.is_none(), "the provider was never recorded, so it stays unknown");
    }
}

#[test]
fn a_fresh_library_and_a_migrated_one_agree_on_every_column() {
    let scratch = Scratch::new();
    let mut fresh = empty_library();
    migrate_library_schema(&mut fresh, Some(&scratch.0)).unwrap();
    let mut migrated = version_three();
    migrate_library_schema(&mut migrated, Some(&scratch.0)).unwrap();

    assert_eq!(version(&fresh), classroom_storage::SCHEMA_VERSION);
    assert_eq!(columns(&fresh), MIGRATED_COLUMNS);
    assert_eq!(columns(&fresh), columns(&migrated));
}

#[test]
fn a_failure_midway_through_v4_rolls_back_to_version_three() {
    let scratch = Scratch::new();
    let mut db = version_three();
    // A library that already carries `provider` makes the v4 patch stop partway
    // through: the earlier ALTERs must not survive.
    db.execute_batch("ALTER TABLE cloud_requests ADD COLUMN provider TEXT;")
        .unwrap();
    let before = columns(&db);

    assert!(migrate_library_schema(&mut db, Some(&scratch.0)).is_err());
    assert_eq!(version(&db), 3);
    assert_eq!(columns(&db), before);
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM cloud_requests", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        2
    );
    // The pre-migration snapshot is the only way back from a partial attempt.
    assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 1);
}

#[test]
fn one_attempt_id_may_be_recorded_once_but_legacy_rows_carry_no_identifier() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("tutor", "OpenAI", "gpt-4.1-mini", "c", "q", None);
    let first = send(&mut db, &fingerprint);
    let duplicate = db.execute(
        "INSERT INTO cloud_requests(attempt_id, state, stage) VALUES(?1, 'pending', 'tutor')",
        [&first.attempt_id],
    );
    assert!(duplicate.is_err(), "a second row for one attempt is refused");

    // Legacy rows all hold NULL, and SQLite allows that many times over.
    let legacy: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM cloud_requests WHERE attempt_id IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(legacy, 2);
}

#[test]
fn a_settled_attempt_records_its_outcome_and_stops_being_open() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("tutor", "OpenAI", "gpt-4.1-mini", "c", "q", None);
    let a = send(&mut db, &fingerprint);
    assert_eq!(a.attempt_no, 1);
    assert!(a.retry_of.is_none());
    assert_eq!(open_attempts(&db).unwrap().len(), 1);

    finish_attempt(&db, &a.attempt_id, &settled(CloudAttemptState::Succeeded)).unwrap();
    let row = attempt_by_id(&db, &a.attempt_id).unwrap().unwrap();
    assert_eq!(row.state, CloudAttemptState::Succeeded);
    assert!(row.finished_at.is_some());
    assert_eq!(row.usage.as_deref(), Some("{\"total_tokens\":9}"));
    assert!(open_attempts(&db).unwrap().is_empty());

    // A replayed settle after a crash must not rewrite a terminal row.
    assert!(finish_attempt(&db, &a.attempt_id, &settled(CloudAttemptState::Failed)).is_err());
    assert_eq!(
        attempt_by_id(&db, &a.attempt_id).unwrap().unwrap().state,
        CloudAttemptState::Succeeded
    );
}

#[test]
fn a_rejected_refusal_fails_and_an_ambiguous_outcome_becomes_unknown() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("tutor", "OpenAI", "gpt-4.1-mini", "c", "q", None);
    let rejected = send(&mut db, &fingerprint);
    finish_attempt(&db, &rejected.attempt_id, &settled(CloudAttemptState::Failed)).unwrap();
    let failed = attempt_by_id(&db, &rejected.attempt_id).unwrap().unwrap();
    assert_eq!(failed.state, CloudAttemptState::Failed);
    assert_eq!(failed.error_class, Some(CloudErrorClass::Rejected));
    assert_eq!(failed.error_http, Some(401));

    let ambiguous = AttemptOutcome {
        state: CloudErrorClass::Ambiguous.terminal_state(),
        model: None,
        usage_json: None,
        error_class: Some(CloudErrorClass::Ambiguous),
        error_http: Some(503),
    };
    let unknown = send(&mut db, &fingerprint);
    finish_attempt(&db, &unknown.attempt_id, &ambiguous).unwrap();
    let row = attempt_by_id(&db, &unknown.attempt_id).unwrap().unwrap();
    assert_eq!(row.state, CloudAttemptState::Unknown);
    assert_eq!(row.error_class, Some(CloudErrorClass::Ambiguous));
    assert_eq!(row.error_http, Some(503));
}

#[test]
fn a_pending_attempt_left_by_a_dead_process_converges_to_unknown() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("tutor", "OpenAI", "gpt-4.1-mini", "c", "q", None);
    let orphan = send(&mut db, &fingerprint);

    let converged = converge_stale_attempts(&mut db, 0).unwrap();
    assert_eq!(converged.len(), 1);
    assert_eq!(
        converged[0].attempt_id.as_deref(),
        Some(orphan.attempt_id.as_str())
    );
    assert_eq!(converged[0].state, CloudAttemptState::Unknown);
    assert_eq!(converged[0].error_class, Some(CloudErrorClass::WorkerLost));
    assert!(converged[0].finished_at.is_some());

    // Convergence is not a rewrite of settled history.
    let history: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM cloud_requests WHERE state='succeeded'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(history, 2);
    assert!(converge_stale_attempts(&mut db, 0).unwrap().is_empty());
}

#[test]
fn a_user_may_abandon_an_unknown_attempt_but_may_not_declare_one_succeeded() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("tutor", "OpenAI", "gpt-4.1-mini", "c", "q", None);
    let u = send(&mut db, &fingerprint);
    converge_stale_attempts(&mut db, 0).unwrap();

    assert!(record_user_decision(&db, &u.attempt_id, CloudAttemptState::Succeeded).is_err());
    assert_eq!(
        attempt_by_id(&db, &u.attempt_id).unwrap().unwrap().state,
        CloudAttemptState::Unknown
    );

    record_user_decision(&db, &u.attempt_id, CloudAttemptState::Abandoned).unwrap();
    assert_eq!(
        attempt_by_id(&db, &u.attempt_id).unwrap().unwrap().state,
        CloudAttemptState::Abandoned
    );
    // Only an unknown attempt is a decision away from being abandoned.
    assert!(record_user_decision(&db, &u.attempt_id, CloudAttemptState::Abandoned).is_err());
}

#[test]
fn retrying_the_same_logical_request_numbers_a_new_attempt_and_links_it_back() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("tutor", "OpenAI", "gpt-4.1-mini", "context", "why", None);
    let one = send(&mut db, &fingerprint);
    assert_eq!(one.attempt_no, 1);
    finish_attempt(&db, &one.attempt_id, &settled(CloudAttemptState::Failed)).unwrap();

    // The retry names the previous row itself: the caller cannot fake the chain.
    let two = send(&mut db, &fingerprint);
    assert_eq!(two.attempt_no, 2);
    assert_eq!(two.retry_of.as_deref(), Some(one.attempt_id.as_str()));
    let latest = latest_attempt_for_fingerprint(&db, &fingerprint)
        .unwrap()
        .unwrap();
    assert_eq!(latest.attempt_id.as_deref(), Some(two.attempt_id.as_str()));
    assert_eq!(latest.attempt_no, 2);
    // The first attempt keeps its own record: a retry never overwrites a bill.
    assert_eq!(
        attempt_by_id(&db, &one.attempt_id).unwrap().unwrap().state,
        CloudAttemptState::Failed
    );
}

#[test]
fn the_unsettled_list_carries_in_flight_unprovable_and_billed_attempts() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let pending = send(
        &mut db,
        &request_fingerprint("tutor", "OpenAI", "gpt-4.1-mini", "c", "q", None),
    );
    let done = send(
        &mut db,
        &request_fingerprint("tutor", "OpenAI", "m", "c", "q2", None),
    );
    finish_attempt(&db, &done.attempt_id, &settled(CloudAttemptState::Succeeded)).unwrap();
    let unsure = send(
        &mut db,
        &request_fingerprint("tutor", "OpenAI", "m", "c", "q3", None),
    );
    finish_attempt(
        &db,
        &unsure.attempt_id,
        &AttemptOutcome {
            state: CloudErrorClass::WorkerLost.terminal_state(),
            model: None,
            usage_json: None,
            error_class: Some(CloudErrorClass::WorkerLost),
            error_http: None,
        },
    )
    .unwrap();
    let billed = send(
        &mut db,
        &request_fingerprint("notes", "OpenAI", "m", "c", "q4", None),
    );
    finish_attempt(
        &db,
        &billed.attempt_id,
        &AttemptOutcome {
            state: CloudErrorClass::ResultUnusable.terminal_state(),
            model: Some("gpt-4.1-mini".into()),
            usage_json: Some("{\"total_tokens\":9}".into()),
            error_class: Some(CloudErrorClass::ResultUnusable),
            error_http: Some(200),
        },
    )
    .unwrap();

    let ids: Vec<String> = unsettled_attempts(&db)
        .unwrap()
        .into_iter()
        .filter_map(|attempt| attempt.attempt_id)
        .collect();
    assert_eq!(ids.len(), 3);
    assert!(ids.contains(&pending.attempt_id));
    assert!(ids.contains(&unsure.attempt_id));
    assert!(
        ids.contains(&billed.attempt_id),
        "a billed-but-unusable attempt blocks the gate, so it must be visible"
    );
    // Legacy rows never appear: they cannot be acted on.
    assert!(unsettled_attempts(&db)
        .unwrap()
        .iter()
        .all(|attempt| attempt.attempt_id.is_some()));
}

/// 用**真实课堂库的副本**验证 v4 → 5 迁移。
///
/// 默认跳过：它依赖一个外部文件，仓库里不该有用户数据。
/// 手动运行：
///   `CLASSROOM_MIGRATION_FIXTURE=<副本路径> cargo test -- --ignored real_v4`
///
/// 副本必须用 SQLite 的 backup API 生成。直接复制 `.db` 会漏掉 `-wal` 里尚未
/// 合并的事务——第一次尝试时副本读出来是 `user_version = 0`，就是这个原因。
#[test]
#[ignore = "needs CLASSROOM_MIGRATION_FIXTURE pointing at a copy of a real v4 library"]
fn a_real_v4_library_migrates_and_keeps_every_row() {
    let path = std::env::var("CLASSROOM_MIGRATION_FIXTURE")
        .expect("CLASSROOM_MIGRATION_FIXTURE 应指向一个真实 v4 库的副本");

    // fixture 是只读输入。测试改的是它的一份副本——
    // 早先这个测试直接迁移了传入的文件，第二次跑就报"版本已是 5"。
    let scratch = Scratch::new();
    let working = scratch.0.join("fixture.db");
    // fixture 应当是一个没有 -wal 伴生文件的单文件库（用 SQLite 的 backup API 生成），
    // 所以直接复制是安全的。如果它带着 WAL，这里会读不到最新状态——
    // 第一次尝试时我就踩过这个坑。
    std::fs::copy(&path, &working).expect("复制 fixture 到工作目录");
    let mut db = Connection::open(&working).expect("打开工作副本");

    let start = version(&db);
    assert_eq!(start, 4, "fixture 应当是 v4，实际 {start}");

    let before: Vec<(String, String)> = db
        .prepare("SELECT id, data FROM lessons ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();

    migrate_library_schema(&mut db, None).expect("迁移到 5");

    assert_eq!(version(&db), classroom_storage::SCHEMA_VERSION);

    let after: Vec<(String, String)> = db
        .prepare("SELECT id, data FROM lessons ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();

    assert_eq!(before.len(), after.len(), "课堂数量必须不变");
    assert_eq!(before, after, "迁移不得改动任何旧行，一个字都不行");

    // 新表就位，但一行数据都不写——PR A 只建表。
    let libraries: i64 = db
        .query_row("SELECT count(*) FROM libraries", [], |row| row.get(0))
        .unwrap();
    assert_eq!(libraries, 0, "建表不应写入任何 Library 记录");

    for name in ["objects", "assets", "transcript_segments", "note_revisions", "stage_attempts"] {
        let exists: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                [name],
                |row| row.get(0),
            )
            .unwrap();
        assert!(exists, "缺少表 {name}");
    }

    let integrity: String = db
        .pragma_query_value(None, "integrity_check", |row| row.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
}

// ============================================================================
// The gate: when is a second send allowed?
//
// Every cloud request — tutor and pipeline stages alike — asks
// `begin_attempt` before a byte leaves the machine. The tests below pin the
// answer for each state the ledger can hold.
// ============================================================================

#[test]
fn a_second_identical_request_is_refused_while_the_first_is_in_flight() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("notes", "OpenAI", "m", "c", "q", None);
    let first = send(&mut db, &fingerprint);

    let (reason, blocked) = block_of(&mut db, &fingerprint);
    assert_eq!(reason, CloudBlock::InFlight);
    assert_eq!(blocked, first.attempt_id);
    // The refusal wrote nothing: one row, still pending.
    let rows: i64 = db
        .query_row("SELECT COUNT(*) FROM cloud_requests WHERE request_fingerprint=?1", [&fingerprint], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}

#[test]
fn an_unresolved_outcome_blocks_until_the_user_decides() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("cleanup", "OpenAI", "m", "c", "q", None);
    let first = send(&mut db, &fingerprint);
    finish_attempt(
        &db,
        &first.attempt_id,
        &AttemptOutcome {
            state: CloudErrorClass::Ambiguous.terminal_state(),
            model: None,
            usage_json: None,
            error_class: Some(CloudErrorClass::Ambiguous),
            error_http: Some(503),
        },
    )
    .unwrap();

    assert_eq!(block_of(&mut db, &fingerprint).0, CloudBlock::Unresolved);

    // The user says "I am not retrying": that is a decision, and it releases the
    // gate for a later run under the same fingerprint.
    record_user_decision(&db, &first.attempt_id, CloudAttemptState::Abandoned).unwrap();
    assert_eq!(send(&mut db, &fingerprint).attempt_no, 2);
}

#[test]
fn a_lost_worker_is_unresolved_rather_than_resendable() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("vision", "OpenAI", "m", "c", "q", None);
    let first = send(&mut db, &fingerprint);
    finish_attempt(
        &db,
        &first.attempt_id,
        &AttemptOutcome {
            state: CloudErrorClass::WorkerLost.terminal_state(),
            model: None,
            usage_json: None,
            error_class: Some(CloudErrorClass::WorkerLost),
            error_http: None,
        },
    )
    .unwrap();
    assert_eq!(block_of(&mut db, &fingerprint).0, CloudBlock::Unresolved);
}

#[test]
fn a_request_that_never_left_is_allowed_again_without_asking() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("notes", "OpenAI", "m", "c", "q", None);
    let first = send(&mut db, &fingerprint);
    finish_attempt(
        &db,
        &first.attempt_id,
        &AttemptOutcome {
            state: CloudErrorClass::PreSend.terminal_state(),
            model: None,
            usage_json: None,
            error_class: Some(CloudErrorClass::PreSend),
            error_http: None,
        },
    )
    .unwrap();

    // Nothing was billed, so asking again is free and needs no confirmation.
    let second = send(&mut db, &fingerprint);
    assert_eq!(second.attempt_no, 2);
    assert_eq!(second.retry_of.as_deref(), Some(first.attempt_id.as_str()));
}

#[test]
fn a_rejected_refusal_is_allowed_again_without_asking() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("notes", "OpenAI", "m", "c", "q", None);
    let first = send(&mut db, &fingerprint);
    finish_attempt(&db, &first.attempt_id, &settled(CloudAttemptState::Failed)).unwrap();
    assert_eq!(send(&mut db, &fingerprint).attempt_no, 2);
}

#[test]
fn a_billed_unusable_answer_blocks_until_the_user_acknowledges() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("notes", "OpenAI", "m", "c", "q", None);
    let first = send(&mut db, &fingerprint);
    let billed = AttemptOutcome {
        state: CloudErrorClass::ResultUnusable.terminal_state(),
        model: Some("gpt-4.1-mini".into()),
        usage_json: Some("{\"total_tokens\":4000}".into()),
        error_class: Some(CloudErrorClass::ResultUnusable),
        error_http: Some(200),
    };
    finish_attempt(&db, &first.attempt_id, &billed).unwrap();
    // The record proves money was spent, even though the attempt reads `failed`.
    assert_eq!(
        attempt_by_id(&db, &first.attempt_id).unwrap().unwrap().state,
        CloudAttemptState::Failed
    );
    assert_eq!(
        block_of(&mut db, &fingerprint).0,
        CloudBlock::AlreadyBilled,
        "a billed answer must not be replaced by silently buying a second one"
    );

    record_user_decision(&db, &first.attempt_id, CloudAttemptState::Acknowledged).unwrap();
    let second = send(&mut db, &fingerprint);
    assert_eq!(second.attempt_no, 2);
    assert!(second.retry_of.is_some());
}

#[test]
fn an_acknowledgement_only_applies_to_a_billed_attempt() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("notes", "OpenAI", "m", "c", "q", None);
    let first = send(&mut db, &fingerprint);
    // Pre-send: nothing was billed, so there is nothing to acknowledge.
    finish_attempt(
        &db,
        &first.attempt_id,
        &AttemptOutcome {
            state: CloudErrorClass::PreSend.terminal_state(),
            model: None,
            usage_json: None,
            error_class: Some(CloudErrorClass::PreSend),
            error_http: None,
        },
    )
    .unwrap();
    assert!(record_user_decision(&db, &first.attempt_id, CloudAttemptState::Acknowledged).is_err());
    assert_eq!(
        attempt_by_id(&db, &first.attempt_id).unwrap().unwrap().state,
        CloudAttemptState::Failed
    );
}

#[test]
fn a_settled_row_with_no_error_class_is_not_assumed_cheap() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("notes", "OpenAI", "m", "c", "q", None);
    let first = send(&mut db, &fingerprint);
    finish_attempt(
        &db,
        &first.attempt_id,
        &AttemptOutcome {
            state: CloudAttemptState::Failed,
            model: None,
            usage_json: None,
            error_class: None,
            error_http: None,
        },
    )
    .unwrap();
    // `failed` with no class explains nothing; the expensive reading wins.
    assert_eq!(block_of(&mut db, &fingerprint).0, CloudBlock::Unresolved);
}

/// Two threads, two connections, one logical request. The read and the insert
/// share one IMMEDIATE transaction, so the second caller must see the first
/// caller's pending row instead of an empty history.
#[test]
fn two_threads_racing_the_same_request_get_exactly_one_admission() {
    let scratch = Scratch::new();
    let path = scratch.0.join("race.db");
    {
        let mut db = version_three_at(&path);
        migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    }
    let fingerprint = request_fingerprint("notes", "OpenAI", "m", "context", "race", None);

    let mut handles = Vec::new();
    for _ in 0..2 {
        let path = path.clone();
        let fingerprint = fingerprint.clone();
        handles.push(std::thread::spawn(move || {
            let mut db = Connection::open(&path).unwrap();
            db.busy_timeout(std::time::Duration::from_secs(10)).unwrap();
            matches!(
                begin_attempt(&mut db, &new_attempt(&fingerprint)).unwrap(),
                CloudAdmission::Allowed(_)
            )
        }));
    }
    let allowed = handles
        .into_iter()
        .filter(|_| true)
        .map(|handle| handle.join().unwrap())
        .filter(|allowed| *allowed)
        .count();
    assert_eq!(allowed, 1, "exactly one of two racing senders may spend money");

    let db = Connection::open(&path).unwrap();
    let rows: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM cloud_requests WHERE request_fingerprint=?1",
            [&fingerprint],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rows, 1);
}

/// The app dies between recording the intent and hearing back. On the next start
/// the row is converged to `unknown`, and the gate refuses to resend it.
#[test]
fn a_request_recorded_before_a_crash_is_never_resent() {
    let scratch = Scratch::new();
    let path = scratch.0.join("crash.db");
    let fingerprint = request_fingerprint("notes", "OpenAI", "m", "context", "crash", None);
    {
        let mut db = version_three_at(&path);
        migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
        let recorded = send(&mut db, &fingerprint);
        assert_eq!(recorded.attempt_no, 1);
        // No settle: this is the crash.
    }

    let mut db = Connection::open(&path).unwrap();
    let converged = converge_stale_attempts(&mut db, 0).unwrap();
    assert_eq!(converged.len(), 1);
    assert_eq!(converged[0].state, CloudAttemptState::Unknown);

    let (reason, _) = block_of(&mut db, &fingerprint);
    assert_eq!(
        reason,
        CloudBlock::Unresolved,
        "a request that may have been billed must not be resent on its own"
    );
}

// ============================================================================
// Execution records: one row per physical execution, local or remote.
// ============================================================================

#[test]
fn a_cloud_request_and_its_execution_record_share_one_id_and_one_transaction() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    db.execute(
        "INSERT INTO libraries(id,name,root_path) VALUES('lib','L','C:\\classroom')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO lessons(id,data,library_id,title) VALUES('L1','{}','lib','课')",
        [],
    )
    .unwrap();

    let fingerprint = request_fingerprint("notes", "OpenAI", "m", "c", "q", None);
    let mut request = new_attempt(&fingerprint);
    request.lesson_id = Some("L1");
    let admission = match begin_attempt(&mut db, &request).unwrap() {
        CloudAdmission::Allowed(admission) => admission,
        CloudAdmission::Blocked { reason, .. } => panic!("{reason:?}"),
    };

    let (lesson_id, state, provider): (String, String, Option<String>) = db
        .query_row(
            "SELECT lesson_id, state, provider FROM stage_attempts WHERE id=?1",
            [&admission.attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(lesson_id, "L1");
    assert_eq!(state, "running");
    assert_eq!(provider.as_deref(), Some("OpenAI"));

    finish_attempt(&db, &admission.attempt_id, &settled(CloudAttemptState::Failed)).unwrap();
    let (state, finished, duration): (String, Option<String>, Option<i64>) = db
        .query_row(
            "SELECT state, finished_at, duration_ms FROM stage_attempts WHERE id=?1",
            [&admission.attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(state, "failed", "结算云端记录必须同时结算执行记录");
    assert!(finished.is_some());
    assert!(duration.is_some());
}

#[test]
fn a_local_execution_is_recorded_without_touching_the_bill() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    db.execute(
        "INSERT INTO lessons(id,data) VALUES('L1','{}')",
        [],
    )
    .unwrap();

    let id = begin_local_execution(&db, "L1", Some("A1"), "cleanup", None, None)
        .unwrap()
        .expect("存在的课堂应当拿到执行 id");
    finish_execution(&db, &id, "succeeded", None).unwrap();

    let (stage, state, attempt_no): (String, String, i64) = db
        .query_row(
            "SELECT stage, state, attempt_no FROM stage_attempts WHERE id=?1",
            [&id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!((stage.as_str(), state.as_str(), attempt_no), ("cleanup", "succeeded", 1));

    let billed: i64 = db
        .query_row("SELECT count(*) FROM cloud_requests", [], |row| row.get(0))
        .unwrap();
    assert_eq!(billed, 2, "本地阶段不产生账单：只有 fixture 自带的两条旧记录");
}

#[test]
fn a_execution_a_dead_process_left_running_converges_to_unknown() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    db.execute("INSERT INTO lessons(id,data) VALUES('L1','{}')", [])
        .unwrap();
    let id = begin_local_execution(&db, "L1", None, "asr", None, None)
        .unwrap()
        .unwrap();

    assert_eq!(converge_stale_executions(&db).unwrap(), 1);
    let (state, error): (String, Option<String>) = db
        .query_row(
            "SELECT state, error_class FROM stage_attempts WHERE id=?1",
            [&id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "unknown");
    assert_eq!(error.as_deref(), Some("interrupted"));
    // Converging twice changes nothing.
    assert_eq!(converge_stale_executions(&db).unwrap(), 0);
}

