//! Durable cloud-attempt ledger: schema v4 migration, state machine and gates.
use classroom_storage::{
    attempt_by_id, begin_attempt, converge_stale_attempts, finish_attempt,
    latest_attempt_for_fingerprint, migrate_library_schema, open_attempts, record_user_decision,
    request_fingerprint, unsettled_attempts, AttemptOutcome, CloudAttemptState, CloudErrorClass,
    NewAttempt,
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

/// A v3 library: the five-column ledger plus two rows that predate attempts.
fn version_three() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "PRAGMA user_version = 3;
         CREATE TABLE lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL);
         CREATE TABLE courses(name TEXT PRIMARY KEY);
         CREATE TABLE jobs(lesson TEXT PRIMARY KEY);
         CREATE TABLE source_imports(batch TEXT, lesson TEXT, asset TEXT PRIMARY KEY, extension TEXT);
         CREATE TABLE removed_lessons(id TEXT PRIMARY KEY, data TEXT, removed_at TEXT);
         CREATE TABLE job_queue_order(lesson TEXT PRIMARY KEY, priority INTEGER, queued_at INTEGER);
         CREATE TABLE cloud_requests(
             sent_at TEXT DEFAULT CURRENT_TIMESTAMP, model TEXT, usage TEXT,
             text_chars INTEGER, images INTEGER);
         INSERT INTO cloud_requests(model, usage, text_chars, images)
             VALUES('gpt-4.1-mini', '{\"total_tokens\":12}', 900, 0);
         INSERT INTO cloud_requests(model, usage, text_chars, images)
             VALUES('deepseek-chat', '{}', 40, 1);",
    )
    .unwrap();
    db
}

fn empty_library() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL);")
        .unwrap();
    db
}

fn new_attempt<'a>(id: &'a str, fingerprint: &'a str) -> NewAttempt<'a> {
    NewAttempt {
        attempt_id: id,
        retry_of: None,
        stage: "tutor",
        provider: "OpenAI",
        model: "gpt-4.1-mini",
        fingerprint,
        text_chars: 120,
        images: false,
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

const MIGRATED_COLUMNS: [&str; 15] = [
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
    assert_eq!(version(&db), 6);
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
fn a_fresh_library_and_a_migrated_one_agree_on_the_fifteen_columns() {
    let scratch = Scratch::new();
    let mut fresh = empty_library();
    migrate_library_schema(&mut fresh, Some(&scratch.0)).unwrap();
    let mut migrated = version_three();
    migrate_library_schema(&mut migrated, Some(&scratch.0)).unwrap();

    assert_eq!(version(&fresh), 6);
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
    begin_attempt(&mut db, &new_attempt("first", &fingerprint)).unwrap();
    let duplicate = db.execute(
        "INSERT INTO cloud_requests(attempt_id, state, stage) VALUES('first', 'pending', 'tutor')",
        [],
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
    assert_eq!(begin_attempt(&mut db, &new_attempt("a", &fingerprint)).unwrap(), 1);
    assert_eq!(open_attempts(&db).unwrap().len(), 1);

    finish_attempt(&db, "a", &settled(CloudAttemptState::Succeeded)).unwrap();
    let row = attempt_by_id(&db, "a").unwrap().unwrap();
    assert_eq!(row.state, CloudAttemptState::Succeeded);
    assert!(row.finished_at.is_some());
    assert_eq!(row.usage.as_deref(), Some("{\"total_tokens\":9}"));
    assert!(open_attempts(&db).unwrap().is_empty());

    // A replayed settle after a crash must not rewrite a terminal row.
    assert!(finish_attempt(&db, "a", &settled(CloudAttemptState::Failed)).is_err());
    assert_eq!(
        attempt_by_id(&db, "a").unwrap().unwrap().state,
        CloudAttemptState::Succeeded
    );
}

#[test]
fn a_rejected_refusal_fails_and_an_ambiguous_outcome_becomes_unknown() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("tutor", "OpenAI", "gpt-4.1-mini", "c", "q", None);
    begin_attempt(&mut db, &new_attempt("rejected", &fingerprint)).unwrap();
    finish_attempt(&db, "rejected", &settled(CloudAttemptState::Failed)).unwrap();
    let failed = attempt_by_id(&db, "rejected").unwrap().unwrap();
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
    begin_attempt(&mut db, &new_attempt("unknown", &fingerprint)).unwrap();
    finish_attempt(&db, "unknown", &ambiguous).unwrap();
    let row = attempt_by_id(&db, "unknown").unwrap().unwrap();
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
    begin_attempt(&mut db, &new_attempt("orphan", &fingerprint)).unwrap();

    let converged = converge_stale_attempts(&mut db, 0).unwrap();
    assert_eq!(converged.len(), 1);
    assert_eq!(converged[0].attempt_id.as_deref(), Some("orphan"));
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
    begin_attempt(&mut db, &new_attempt("u", &fingerprint)).unwrap();
    converge_stale_attempts(&mut db, 0).unwrap();

    assert!(record_user_decision(&db, "u", CloudAttemptState::Succeeded).is_err());
    assert_eq!(
        attempt_by_id(&db, "u").unwrap().unwrap().state,
        CloudAttemptState::Unknown
    );

    record_user_decision(&db, "u", CloudAttemptState::Abandoned).unwrap();
    assert_eq!(
        attempt_by_id(&db, "u").unwrap().unwrap().state,
        CloudAttemptState::Abandoned
    );
    // Only an unknown attempt is a decision away from being abandoned.
    assert!(record_user_decision(&db, "u", CloudAttemptState::Abandoned).is_err());
}

#[test]
fn retrying_the_same_logical_request_numbers_a_new_attempt_and_links_it_back() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("tutor", "OpenAI", "gpt-4.1-mini", "context", "why", None);
    assert_eq!(begin_attempt(&mut db, &new_attempt("one", &fingerprint)).unwrap(), 1);
    finish_attempt(&db, "one", &settled(CloudAttemptState::Failed)).unwrap();

    let retry = NewAttempt {
        retry_of: Some("one"),
        ..new_attempt("two", &fingerprint)
    };
    assert_eq!(begin_attempt(&mut db, &retry).unwrap(), 2);
    let latest = latest_attempt_for_fingerprint(&db, &fingerprint)
        .unwrap()
        .unwrap();
    assert_eq!(latest.attempt_id.as_deref(), Some("two"));
    assert_eq!(latest.attempt_no, 2);
    assert_eq!(latest.retry_of.as_deref(), Some("one"));
    // The first attempt keeps its own record: a retry never overwrites a bill.
    assert_eq!(
        attempt_by_id(&db, "one").unwrap().unwrap().state,
        CloudAttemptState::Failed
    );
}

#[test]
fn the_unsettled_list_carries_both_in_flight_and_unprovable_attempts() {
    let scratch = Scratch::new();
    let mut db = version_three();
    migrate_library_schema(&mut db, Some(&scratch.0)).unwrap();
    let fingerprint = request_fingerprint("tutor", "OpenAI", "gpt-4.1-mini", "c", "q", None);
    begin_attempt(&mut db, &new_attempt("pending", &fingerprint)).unwrap();
    begin_attempt(
        &mut db,
        &new_attempt("done", &request_fingerprint("tutor", "OpenAI", "m", "c", "q2", None)),
    )
    .unwrap();
    finish_attempt(&db, "done", &settled(CloudAttemptState::Succeeded)).unwrap();
    begin_attempt(
        &mut db,
        &new_attempt("unsure", &request_fingerprint("tutor", "OpenAI", "m", "c", "q3", None)),
    )
    .unwrap();
    finish_attempt(
        &db,
        "unsure",
        &AttemptOutcome {
            state: CloudErrorClass::WorkerLost.terminal_state(),
            model: None,
            usage_json: None,
            error_class: Some(CloudErrorClass::WorkerLost),
            error_http: None,
        },
    )
    .unwrap();

    let ids: Vec<String> = unsettled_attempts(&db)
        .unwrap()
        .into_iter()
        .filter_map(|attempt| attempt.attempt_id)
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&"pending".to_owned()));
    assert!(ids.contains(&"unsure".to_owned()));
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

    assert_eq!(version(&db), 6);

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
