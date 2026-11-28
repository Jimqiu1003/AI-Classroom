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

/// Pipeline stages that may call a cloud provider.
pub const CLOUD_STAGES: [&str; 4] = ["tutor", "notes", "cleanup", "vision"];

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
}

impl CloudAttemptState {
    pub const ALL: [Self; 5] = [
        Self::Pending,
        Self::Succeeded,
        Self::Failed,
        Self::Unknown,
        Self::Abandoned,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
            Self::Abandoned => "abandoned",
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

/// A request about to be sent. The attempt number is derived from the ledger,
/// not supplied by the caller, so two callers cannot claim the same number.
pub struct NewAttempt<'a> {
    pub attempt_id: &'a str,
    pub retry_of: Option<&'a str>,
    pub stage: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub fingerprint: &'a str,
    pub text_chars: i64,
    pub images: bool,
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
     error_class, error_http, sent_at, finished_at, text_chars, images, usage, request_fingerprint";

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
    })
}

/// Record the attempt before any byte leaves the machine, and commit it so a
/// crash between here and the send still leaves evidence of what was in flight.
/// Returns the attempt number assigned within this fingerprint's history.
pub fn begin_attempt(db: &mut Connection, attempt: &NewAttempt<'_>) -> Result<i64> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let history: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM cloud_requests WHERE request_fingerprint=?1",
            [attempt.fingerprint],
            |row| row.get(0),
        )
        .map_err(err)?;
    let attempt_no = history + 1;
    tx.execute(
        "INSERT INTO cloud_requests(
             attempt_id, retry_of, attempt_no, state, stage, provider, model,
             request_fingerprint, text_chars, images, sent_at)
         VALUES(?1,?2,?3,'pending',?4,?5,?6,?7,?8,?9,strftime('%Y-%m-%d %H:%M:%S','now'))",
        params![
            attempt.attempt_id,
            attempt.retry_of,
            attempt_no,
            attempt.stage,
            attempt.provider,
            attempt.model,
            attempt.fingerprint,
            attempt.text_chars,
            i64::from(attempt.images),
        ],
    )
    .map_err(err)?;
    tx.commit().map_err(err)?;
    Ok(attempt_no)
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
    Ok(())
}

/// Attempts still considered in flight.
pub fn open_attempts(db: &Connection) -> Result<Vec<CloudAttempt>> {
    collect(
        db,
        &format!("SELECT {COLUMNS} FROM cloud_requests WHERE state='pending' AND attempt_id IS NOT NULL ORDER BY sent_at DESC, rowid DESC"),
    )
}

/// Attempts the user has to decide about: still in flight, or unprovable.
pub fn unsettled_attempts(db: &Connection) -> Result<Vec<CloudAttempt>> {
    collect(
        db,
        &format!("SELECT {COLUMNS} FROM cloud_requests WHERE state IN ('pending','unknown') AND attempt_id IS NOT NULL ORDER BY sent_at DESC, rowid DESC"),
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
    db.query_row(
        &format!("SELECT {COLUMNS} FROM cloud_requests WHERE request_fingerprint=?1 ORDER BY rowid DESC LIMIT 1"),
        [fingerprint],
        read_attempt,
    )
    .optional()
    .map_err(err)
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

/// Apply a user decision. Only `abandoned` is a decision this layer accepts:
/// deciding an unknown attempt succeeded would invent a result nobody received,
/// and retrying is a new attempt that points back here with `retry_of`.
pub fn record_user_decision(
    db: &Connection,
    attempt_id: &str,
    decision: CloudAttemptState,
) -> Result<()> {
    if decision != CloudAttemptState::Abandoned {
        return Err("未知状态的云端请求只能标记为放弃，重试需要新建一次尝试".into());
    }
    let changed = db
        .execute(
            "UPDATE cloud_requests
                SET state='abandoned', finished_at=COALESCE(finished_at, strftime('%Y-%m-%d %H:%M:%S','now'))
              WHERE attempt_id=?1 AND state='unknown'",
            [attempt_id],
        )
        .map_err(err)?;
    if changed == 0 {
        return Err("只有状态未知的云端请求可以放弃".into());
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

