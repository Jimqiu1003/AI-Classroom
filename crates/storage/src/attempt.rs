//! Durable records for cloud requests.
//!
//! A cloud request is physical work that may already have been billed, so it is
//! recorded before it leaves this machine (`state='pending'`) and settled after
//! it returns. When the outcome cannot be proven the row stops at `unknown` and
//! only a user decision may move it: retrying silently would buy the same
//! answer twice.
use super::{err, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Pipeline stages and commands that may call a cloud provider. `summary` is
/// included because the worker sends it from the same loop branch as the others:
/// leaving it out would let one stage spend money unrecorded.
pub const CLOUD_STAGES: [&str; 5] = ["tutor", "notes", "cleanup", "vision", "summary"];

/// Why a cloud attempt did not succeed, as far as this machine can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudErrorClass {
    /// The request provably never left this machine.
    PreSend,
    /// The provider answered with a refusal (4xx/3xx); nothing was inferred.
    Rejected,
    /// Bytes may have reached the provider; the outcome is unknown.
    Ambiguous,
    /// The provider finished and billed, but the answer is unusable.
    ResultUnusable,
    /// The worker process died; whether it had answered is unknown.
    WorkerLost,
}

impl CloudErrorClass {
    pub const ALL: [Self; 5] = [
        Self::PreSend,
        Self::Rejected,
        Self::Ambiguous,
        Self::ResultUnusable,
        Self::WorkerLost,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PreSend => "pre_send",
            Self::Rejected => "rejected",
            Self::Ambiguous => "ambiguous",
            Self::ResultUnusable => "result_unusable",
            Self::WorkerLost => "worker_lost",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|class| class.as_str() == value)
    }

    /// Only a request that never left this machine may be resent without asking.
    pub fn safe_to_resend(self) -> bool {
        matches!(self, Self::PreSend)
    }

    /// The state a failed attempt settles into.
    pub fn terminal_state(self) -> CloudAttemptState {
        match self {
            Self::Ambiguous | Self::WorkerLost => CloudAttemptState::Unknown,
            Self::PreSend | Self::Rejected | Self::ResultUnusable => CloudAttemptState::Failed,
        }
    }
}

/// Lifecycle of one cloud attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudAttemptState {
    /// Recorded and possibly in flight. Never assumed to be either outcome.
    Pending,
    Succeeded,
    Failed,
    /// Outcome unprovable; only a user decision moves it.
    Unknown,
    /// The user decided not to retry an unknown attempt.
    Abandoned,
    /// The provider billed an answer this machine could not use, and the user
    /// has said they know a resend costs again. Only `result_unusable` reaches
    /// this state; a plain failure needs no acknowledgement.
    Acknowledged,
}

impl CloudAttemptState {
    pub const ALL: [Self; 6] = [
        Self::Pending,
        Self::Succeeded,
        Self::Failed,
        Self::Unknown,
        Self::Abandoned,
        Self::Acknowledged,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
            Self::Abandoned => "abandoned",
            Self::Acknowledged => "acknowledged",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == value)
    }

    pub fn is_open(self) -> bool {
        matches!(self, Self::Pending)
    }

    pub fn needs_user_decision(self) -> bool {
        matches!(self, Self::Unknown)
    }

    /// A settled attempt is never rewritten automatically.
    pub fn is_terminal(self) -> bool {
        !self.is_open()
    }
}

/// A request about to be sent. Neither the attempt id nor the attempt number is
/// supplied by the caller: both are derived inside the gate's transaction, so two
/// callers cannot claim the same number and `retry_of` cannot be faked.
///
/// `lesson_id` / `asset_id` are what the money is being spent on. They are not
/// part of the fingerprint — the fingerprint is the identity of the *question* —
/// but they are what makes a row answerable later: "which lesson is stuck, and
/// what did it cost".
pub struct NewCloudRequest<'a> {
    pub stage: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub fingerprint: &'a str,
    pub text_chars: i64,
    pub images: bool,
    pub lesson_id: Option<&'a str>,
    pub asset_id: Option<&'a str>,
    /// Content hash of the asset the stage reads, kept on the execution record.
    pub source_sha: Option<&'a str>,
}

/// Why a send was refused. Each variant is a different thing the user has to do,
/// so the caller must not collapse them into one "failed" message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudBlock {
    /// The same logical request is already recorded as in flight. Sending again
    /// while the first one may still answer would buy the answer twice.
    InFlight,
    /// An earlier attempt ended where this machine cannot prove the outcome.
    /// Only a user decision moves it.
    Unresolved,
    /// The provider finished and billed, and the answer was unusable. A resend is
    /// legitimate but costs money again, so the user has to say so first.
    AlreadyBilled,
}

impl CloudBlock {
    pub fn message(self) -> &'static str {
        match self {
            Self::InFlight => "同一请求正在等待服务商返回，未重复发送",
            Self::Unresolved => {
                "同一请求上次结局未知，可能已计费；请先在云端请求记录中确认，未自动重发"
            }
            Self::AlreadyBilled => {
                "同一请求上次已被计费但结果不可用，重发会产生第二次费用；请先在云端请求记录中确认"
            }
        }
    }
}

/// A send the gate allowed.
#[derive(Clone, Debug)]
pub struct Admission {
    pub attempt_id: String,
    pub attempt_no: i64,
    pub retry_of: Option<String>,
}

/// The one answer every cloud send has to go through.
#[derive(Debug)]
pub enum CloudAdmission {
    Allowed(Admission),
    Blocked {
        reason: CloudBlock,
        previous: CloudAttempt,
    },
}

impl CloudAdmission {
    pub fn allowed(self) -> Option<Admission> {
        match self {
            Self::Allowed(admission) => Some(admission),
            Self::Blocked { .. } => None,
        }
    }
}

/// One recorded physical execution.
#[derive(Clone, Debug, Serialize)]
pub struct CloudAttempt {
    pub attempt_id: Option<String>,
    pub attempt_no: i64,
    pub retry_of: Option<String>,
    pub stage: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// Which lesson this was spent on. NULL on rows written before Schema 9, and
    /// on a tutor question that names no lesson.
    pub lesson_id: Option<String>,
    pub asset_id: Option<String>,
    pub state: CloudAttemptState,
    pub error_class: Option<CloudErrorClass>,
    pub error_http: Option<u16>,
    pub sent_at: String,
    pub finished_at: Option<String>,
    pub text_chars: Option<i64>,
    pub images: Option<i64>,
    pub usage: Option<String>,
    pub request_fingerprint: Option<String>,
}

/// How an attempt settled.
pub struct AttemptOutcome {
    pub state: CloudAttemptState,
    pub model: Option<String>,
    pub usage_json: Option<String>,
    pub error_class: Option<CloudErrorClass>,
    pub error_http: Option<u16>,
}

const COLUMNS: &str = "attempt_id, attempt_no, retry_of, stage, provider, model, state,
     error_class, error_http, sent_at, finished_at, text_chars, images, usage, request_fingerprint,
     lesson_id, asset_id";

fn read_attempt(row: &rusqlite::Row<'_>) -> rusqlite::Result<CloudAttempt> {
    let state: String = row.get(6)?;
    let error_class: Option<String> = row.get(7)?;
    Ok(CloudAttempt {
        attempt_id: row.get(0)?,
        attempt_no: row.get(1)?,
        retry_of: row.get(2)?,
        stage: row.get(3)?,
        provider: row.get(4)?,
        model: row.get(5)?,
        // An unrecognised state must not be silently promoted into a settled one.
        state: CloudAttemptState::parse(&state).unwrap_or(CloudAttemptState::Unknown),
        error_class: error_class.as_deref().and_then(CloudErrorClass::parse),
        error_http: row.get(8)?,
        sent_at: row.get(9)?,
        finished_at: row.get(10)?,
        text_chars: row.get(11)?,
        images: row.get(12)?,
        usage: row.get(13)?,
        request_fingerprint: row.get(14)?,
        lesson_id: row.get(15)?,
        asset_id: row.get(16)?,
    })
}

/// The decision in front of every cloud send. Nothing here looks at the wire
/// body: the state of the previous attempt *under the same fingerprint* is the
/// whole question, and the fingerprint already covers the inputs and the model.
///
/// `None` means "send now"; `Some(block)` means "do not send".
fn gate(previous: Option<&CloudAttempt>) -> Option<CloudBlock> {
    let previous = previous?;
    if previous.state.is_open() {
        return Some(CloudBlock::InFlight);
    }
    if previous.state.needs_user_decision() {
        return Some(CloudBlock::Unresolved);
    }
    // A recorded user decision releases the gate. It has to be checked before
    // the error class: the class still says `ambiguous` or `result_unusable`, and
    // reading the class alone would keep refusing a question the user answered.
    if matches!(
        previous.state,
        CloudAttemptState::Abandoned | CloudAttemptState::Acknowledged
    ) {
        return None;
    }
    // A settled attempt that is not `succeeded` carries the reason it settled.
    // The reason — not the `failed` state — decides whether a resend is free:
    // `pre_send` and `rejected` provably inferred nothing, `result_unusable`
    // provably did and was billed.
    if previous.state == CloudAttemptState::Succeeded {
        return None;
    }
    match previous.error_class {
        Some(CloudErrorClass::PreSend | CloudErrorClass::Rejected) => None,
        Some(CloudErrorClass::ResultUnusable) => Some(CloudBlock::AlreadyBilled),
        Some(CloudErrorClass::Ambiguous | CloudErrorClass::WorkerLost) => {
            // These settle into `unknown`, which the check above already caught.
            // Reaching here means a row whose state and class disagree; treating
            // it as unresolved is the only reading that cannot bill twice.
            Some(CloudBlock::Unresolved)
        }
        // A settled row with no class cannot be explained: refuse and let a
        // human look, instead of assuming the cheap reading.
        None => Some(CloudBlock::Unresolved),
    }
}

/// Record the attempt before any byte leaves the machine, and commit it so a
/// crash between here and the send still leaves evidence of what was in flight.
///
/// The read, the decision and the insert share one `IMMEDIATE` transaction. A
/// deferred transaction would let two senders read "no history" before either
/// writes, and both would then be allowed to spend money on the same question.
pub fn begin_attempt(db: &mut Connection, request: &NewCloudRequest<'_>) -> Result<CloudAdmission> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let previous = latest_in(&tx, request.fingerprint)?;
    if let Some(reason) = gate(previous.as_ref()) {
        // Nothing was written, so dropping the transaction releases the write
        // lock without touching a row.
        drop(tx);
        return Ok(CloudAdmission::Blocked {
            reason,
            previous: previous.expect("a blocked send always has a previous attempt"),
        });
    }
    let history: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM cloud_requests WHERE request_fingerprint=?1",
            [request.fingerprint],
            |row| row.get(0),
        )
        .map_err(err)?;
    let attempt_no = history + 1;
    let attempt_id = uuid::Uuid::new_v4().to_string();
    let retry_of = previous.as_ref().and_then(|row| row.attempt_id.clone());
    tx.execute(
        "INSERT INTO cloud_requests(
             attempt_id, retry_of, attempt_no, state, stage, provider, model,
             request_fingerprint, text_chars, images, sent_at, lesson_id, asset_id)
         VALUES(?1,?2,?3,'pending',?4,?5,?6,?7,?8,?9,strftime('%Y-%m-%d %H:%M:%S','now'),?10,?11)",
        params![
            attempt_id,
            retry_of,
            attempt_no,
            request.stage,
            request.provider,
            request.model,
            request.fingerprint,
            request.text_chars,
            i64::from(request.images),
            request.lesson_id,
            request.asset_id,
        ],
    )
    .map_err(err)?;
    // The execution record and the money record share this one transaction and
    // this one id. Two separate writes could disagree after a crash, and the pair
    // is how the diagnostic report answers "this stage ran, and it cost this".
    //
    // `stage_attempts.lesson_id` is NOT NULL and references `lessons`, so a request
    // that names no lesson (a tutor question with no page attached) has no
    // execution row to write. A lesson id that no longer exists is treated the same
    // way: the money record must never be blocked by a referential nicety.
    if let Some(lesson_id) = request.lesson_id {
        let known: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM lessons WHERE id=?1)",
                [lesson_id],
                |row| row.get(0),
            )
            .map_err(err)?;
        if known {
            // An asset id that no longer exists is recorded as NULL for the same
            // reason: the execution row is evidence, not a constraint on the bill.
            let asset = match request.asset_id {
                Some(asset_id) => existing_asset(&tx, asset_id)?,
                None => None,
            };
            tx.execute(
                "INSERT INTO stage_attempts(
                     id, lesson_id, asset_id, stage, attempt_no, state, provider, model_id,
                     source_sha, request_fingerprint, started_at)
                 VALUES(?1,?2,?3,?4,?5,'running',?6,?7,?8,?9,strftime('%Y-%m-%d %H:%M:%S','now'))",
                params![
                    attempt_id,
                    lesson_id,
                    asset,
                    request.stage,
                    attempt_no,
                    request.provider,
                    request.model,
                    request.source_sha,
                    request.fingerprint,
                ],
            )
            .map_err(err)?;
        }
    }
    tx.commit().map_err(err)?;
    Ok(CloudAdmission::Allowed(Admission {
        attempt_id,
        attempt_no,
        retry_of,
    }))
}

/// An asset id, but only while the row still exists.
///
/// `stage_attempts.asset_id` is `REFERENCES assets(id)`. Recording an id that has
/// been removed would fail the insert, and a missing referent must never be able
/// to stop a money record from being written.
fn existing_asset<'a>(db: &Connection, asset_id: &'a str) -> Result<Option<&'a str>> {
    let known: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM assets WHERE id=?1)",
            [asset_id],
            |row| row.get(0),
        )
        .map_err(err)?;
    Ok(known.then_some(asset_id))
}

/// Record a stage that runs on this machine and therefore buys nothing.
///
/// Local stages need the same evidence as cloud ones — issue #22 could only be
/// diagnosed by noticing that `cleanup` had no attempt at all — but they must not
/// appear in `cloud_requests`, which is a bill.
///
/// Returns the execution id, or `None` when the lesson is not in the database and
/// therefore has no row to hold it.
pub fn begin_local_execution(
    db: &Connection,
    lesson_id: &str,
    asset_id: Option<&str>,
    stage: &str,
    source_sha: Option<&str>,
    fingerprint: Option<&str>,
) -> Result<Option<String>> {
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM lessons WHERE id=?1)",
            [lesson_id],
            |row| row.get(0),
        )
        .map_err(err)?;
    if !exists {
        return Ok(None);
    }
    let attempt_no: i64 = db
        .query_row(
            "SELECT count(*) + 1 FROM stage_attempts WHERE lesson_id=?1 AND stage=?2",
            params![lesson_id, stage],
            |row| row.get(0),
        )
        .map_err(err)?;
    let id = uuid::Uuid::new_v4().to_string();
    let asset = match asset_id {
        Some(asset_id) => existing_asset(db, asset_id)?,
        None => None,
    };
    db.execute(
        "INSERT INTO stage_attempts(
             id, lesson_id, asset_id, stage, attempt_no, state, source_sha,
             request_fingerprint, started_at)
         VALUES(?1,?2,?3,?4,?5,'running',?6,?7,strftime('%Y-%m-%d %H:%M:%S','now'))",
        params![
            id,
            lesson_id,
            asset,
            stage,
            attempt_no,
            source_sha,
            fingerprint
        ],
    )
    .map_err(err)?;
    Ok(Some(id))
}

/// Settle one execution record. It never rewrites a settled row: a replay after a
/// crash must not turn a failure into a success.
pub fn finish_execution(
    db: &Connection,
    id: &str,
    state: &str,
    error_class: Option<&str>,
) -> Result<()> {
    db.execute(
        "UPDATE stage_attempts
            SET state=?2, error_class=?3,
                duration_ms=CASE WHEN started_at IS NULL THEN duration_ms
                    ELSE CAST((julianday('now') - julianday(started_at)) * 86400000 AS INTEGER) END,
                finished_at=strftime('%Y-%m-%d %H:%M:%S','now')
          WHERE id=?1 AND state='running'",
        params![id, state, error_class],
    )
    .map_err(err)?;
    Ok(())
}

/// Executions a dead process left behind. The desktop is a single instance, so at
/// startup every `running` row is an orphan by definition.
pub fn converge_stale_executions(db: &Connection) -> Result<i64> {
    let changed = db
        .execute(
            "UPDATE stage_attempts
                SET state='unknown', error_class=COALESCE(error_class,'interrupted'),
                    finished_at=COALESCE(finished_at, strftime('%Y-%m-%d %H:%M:%S','now'))
              WHERE state='running'",
            [],
        )
        .map_err(err)?;
    Ok(changed as i64)
}

/// Settle an open attempt. A settled attempt is left alone: the same call may be
/// replayed after a crash, and replaying it must not rewrite history.
pub fn finish_attempt(db: &Connection, attempt_id: &str, outcome: &AttemptOutcome) -> Result<()> {
    let changed = db
        .execute(
            "UPDATE cloud_requests
                SET state=?2, model=COALESCE(?3, model), usage=COALESCE(?4, usage),
                    error_class=?5, error_http=?6,
                    finished_at=COALESCE(finished_at, strftime('%Y-%m-%d %H:%M:%S','now'))
              WHERE attempt_id=?1 AND state='pending'",
            params![
                attempt_id,
                outcome.state.as_str(),
                outcome.model,
                outcome.usage_json,
                outcome.error_class.map(CloudErrorClass::as_str),
                outcome.error_http,
            ],
        )
        .map_err(err)?;
    if changed == 0 {
        return Err("云端请求记录已结算或不存在，未改写".into());
    }
    // The execution row was written in the same transaction under the same id, so
    // it settles here too. Two calls that could disagree are one call.
    db.execute(
        "UPDATE stage_attempts
            SET state=?2, error_class=?3, error_http=?4,
                duration_ms=CASE WHEN started_at IS NULL THEN duration_ms
                    ELSE CAST((julianday('now') - julianday(started_at)) * 86400000 AS INTEGER) END,
                finished_at=strftime('%Y-%m-%d %H:%M:%S','now')
          WHERE id=?1 AND state='running'",
        params![
            attempt_id,
            outcome.state.as_str(),
            outcome.error_class.map(CloudErrorClass::as_str),
            outcome.error_http,
        ],
    )
    .map_err(err)?;
    Ok(())
}

/// Attempts still considered in flight.
pub fn open_attempts(db: &Connection) -> Result<Vec<CloudAttempt>> {
    collect(
        db,
        &format!("SELECT {COLUMNS} FROM cloud_requests WHERE state='pending' AND attempt_id IS NOT NULL ORDER BY sent_at DESC, rowid DESC"),
    )
}

/// Attempts the user has to decide about: still in flight, unprovable, or billed
/// but unusable. All three block the gate until a human answers, so all three
/// have to be visible — an invisible blocker is a dead end.
pub fn unsettled_attempts(db: &Connection) -> Result<Vec<CloudAttempt>> {
    collect(
        db,
        &format!(
            "SELECT {COLUMNS} FROM cloud_requests
              WHERE attempt_id IS NOT NULL
                AND (state IN ('pending','unknown')
                     OR (state='failed' AND error_class='result_unusable'))
              ORDER BY sent_at DESC, rowid DESC"
        ),
    )
}

fn collect(db: &Connection, sql: &str) -> Result<Vec<CloudAttempt>> {
    let mut statement = db.prepare(sql).map_err(err)?;
    let rows = statement.query_map([], read_attempt).map_err(err)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(err)
}

pub fn attempt_by_id(db: &Connection, attempt_id: &str) -> Result<Option<CloudAttempt>> {
    db.query_row(
        &format!("SELECT {COLUMNS} FROM cloud_requests WHERE attempt_id=?1"),
        [attempt_id],
        read_attempt,
    )
    .optional()
    .map_err(err)
}

/// The most recent attempt for one logical request.
pub fn latest_attempt_for_fingerprint(
    db: &Connection,
    fingerprint: &str,
) -> Result<Option<CloudAttempt>> {
    latest_in(db, fingerprint)
}

/// Same question, asked from inside a transaction. `Transaction` derefs to
/// `Connection`, so the gate and the public read share one implementation and
/// cannot drift into two different definitions of "the previous attempt".
fn latest_in(db: &Connection, fingerprint: &str) -> Result<Option<CloudAttempt>> {
    db.query_row(
        &format!("SELECT {COLUMNS} FROM cloud_requests WHERE request_fingerprint=?1 ORDER BY rowid DESC LIMIT 1"),
        [fingerprint],
        read_attempt,
    )
    .optional()
    .map_err(err)
}

/// Every cloud request recorded against one lesson, oldest first.
///
/// This is what makes the ledger answerable: the user's question is "why is this
/// lesson stuck, and did I pay for anything", and before Schema 9 the rows could
/// not be tied to a lesson at all.
pub fn attempts_for_lesson(db: &Connection, lesson_id: &str) -> Result<Vec<CloudAttempt>> {
    let mut statement = db
        .prepare(&format!(
            "SELECT {COLUMNS} FROM cloud_requests WHERE lesson_id=?1 ORDER BY sent_at, rowid"
        ))
        .map_err(err)?;
    let rows = statement.query_map([lesson_id], read_attempt).map_err(err)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(err)
}

/// Cloud requests whose lesson is unknown — every row written before Schema 9.
///
/// Listed separately on purpose: they cannot be attributed to a lesson, and
/// guessing one would put a real charge on the wrong class.
pub fn unowned_attempts(db: &Connection) -> Result<Vec<CloudAttempt>> {
    collect(
        db,
        &format!(
            "SELECT {COLUMNS} FROM cloud_requests WHERE lesson_id IS NULL ORDER BY sent_at, rowid"
        ),
    )
}

/// Settle attempts left in flight by a process that is gone. The desktop is a
/// single instance, so at startup every pending row is an orphan by definition;
/// `grace_seconds` exists for callers that want a margin, not because the
/// startup path needs one.
pub fn converge_stale_attempts(
    db: &mut Connection,
    grace_seconds: i64,
) -> Result<Vec<CloudAttempt>> {
    let grace = format!("-{grace_seconds} seconds");
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let stale: Vec<String> = {
        let mut statement = tx
            .prepare(
                "SELECT attempt_id FROM cloud_requests
                  WHERE state='pending' AND attempt_id IS NOT NULL
                    AND sent_at <= strftime('%Y-%m-%d %H:%M:%S','now',?1)",
            )
            .map_err(err)?;
        let rows = statement.query_map([&grace], |row| row.get(0)).map_err(err)?;
        rows.collect::<rusqlite::Result<Vec<String>>>().map_err(err)?
    };
    if !stale.is_empty() {
        tx.execute(
            "UPDATE cloud_requests
                SET state='unknown', error_class=COALESCE(error_class,'worker_lost'),
                    finished_at=COALESCE(finished_at, strftime('%Y-%m-%d %H:%M:%S','now'))
              WHERE state='pending' AND attempt_id IS NOT NULL
                AND sent_at <= strftime('%Y-%m-%d %H:%M:%S','now',?1)",
            [&grace],
        )
        .map_err(err)?;
    }
    tx.commit().map_err(err)?;
    stale
        .iter()
        .map(|id| attempt_by_id(db, id)?.ok_or_else(|| format!("云端请求记录 {id} 消失")))
        .collect()
}

/// Apply a user decision. Two decisions are accepted, one per situation:
///
/// * an `unknown` attempt may be abandoned — the user has no way to learn
///   whether it ran, and choosing not to retry is a decision;
/// * a `failed` attempt with `error_class = result_unusable` may be
///   acknowledged — the provider provably billed and the answer was unusable, so
///   the user is allowed to spend again once they have been told.
///
/// Nothing else. Declaring an unknown attempt succeeded would invent a result
/// nobody received; retrying is a new attempt that points back with `retry_of`.
pub fn record_user_decision(
    db: &Connection,
    attempt_id: &str,
    decision: CloudAttemptState,
) -> Result<()> {
    let (target, from_state, extra) = match decision {
        CloudAttemptState::Abandoned => ("abandoned", "unknown", None),
        CloudAttemptState::Acknowledged => (
            "acknowledged",
            "failed",
            Some(CloudErrorClass::ResultUnusable.as_str()),
        ),
        _ => {
            return Err(
                "云端请求只能标记为放弃（结局未知）或确认重发（已计费但结果不可用）".into(),
            )
        }
    };
    let changed = db
        .execute(
            "UPDATE cloud_requests
                SET state=?2, finished_at=COALESCE(finished_at, strftime('%Y-%m-%d %H:%M:%S','now'))
              WHERE attempt_id=?1 AND state=?3 AND (?4 IS NULL OR error_class=?4)",
            params![attempt_id, target, from_state, extra],
        )
        .map_err(err)?;
    if changed == 0 {
        return Err(match decision {
            CloudAttemptState::Abandoned => "只有状态未知的云端请求可以放弃".into(),
            _ => "只有已计费但结果不可用的云端请求可以确认重发".to_string(),
        });
    }
    Ok(())
}

/// Identity of the *logical* request: the user's question and material, not the
/// wire body. Python composes the final prompt, so a stricter identity has to
/// wait until the template moves into this crate. Fields are length-prefixed so
/// no two field splits can hash alike.
pub fn request_fingerprint(
    stage: &str,
    provider: &str,
    model: &str,
    context: &str,
    question: &str,
    image_sha256: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    for field in [stage, provider, model, context, question] {
        hasher.update(format!("{}:", field.len()).as_bytes());
        hasher.update(field.as_bytes());
    }
    hasher.update(if image_sha256.is_some() { b"image:1" } else { b"image:0" });
    if let Some(image) = image_sha256 {
        hasher.update(image.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

