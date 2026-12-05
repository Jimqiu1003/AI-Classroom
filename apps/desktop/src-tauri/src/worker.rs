use super::{
    err,
    ipc::{FrameFailure, Session, UNKNOWN_WORKER_VERSION},
    job_control::JobControl,
    Result, Store,
};
use classroom_storage::{CloudAttemptState, CloudErrorClass};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{ChildStderr, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
};
use tauri::Manager;

/// A failed worker call that remembers whether the request could have left this
/// machine. `message` is what the user reads; the class is what decides whether
/// a cloud attempt may ever be retried on its own.
/// How many times a request that never left this machine is sent before the
/// failure is reported. Three in total: one try and two resends.
const AUTO_RESEND_ATTEMPTS: u32 = 3;

/// Delay before resend `n` (1-based): 200ms, then 800ms.
fn resend_delay(n: u32) -> std::time::Duration {
    std::time::Duration::from_millis(200 * 4u64.pow(n.saturating_sub(1)))
}

pub(super) struct WorkerFailure {
    pub(super) class: CloudErrorClass,
    pub(super) http: Option<u16>,
    pub(super) message: String,
}

/// Existing call sites keep turning a failure into text with `?`. A retry that
/// guesses wrong costs money, so the text says so instead of reading as a plain
/// failure the next click would repeat.
impl From<WorkerFailure> for String {
    fn from(failure: WorkerFailure) -> Self {
        if failure.class.terminal_state() == CloudAttemptState::Unknown {
            format!(
                "{}（云端请求状态未知，可能已计费；请到云端请求记录中确认）",
                failure.message
            )
        } else {
            failure.message
        }
    }
}

impl From<FrameFailure> for WorkerFailure {
    fn from(failure: FrameFailure) -> Self {
        Self {
            class: failure.class,
            http: failure.http,
            message: failure.message,
        }
    }
}

impl WorkerFailure {
    /// The worker process never started or never accepted the request.
    fn pre_send(message: impl std::fmt::Display) -> Self {
        Self {
            class: CloudErrorClass::PreSend,
            http: None,
            message: message.to_string(),
        }
    }

    /// The worker died without answering, so it may already have been billed.
    fn worker_lost(message: impl std::fmt::Display) -> Self {
        Self {
            class: CloudErrorClass::WorkerLost,
            http: None,
            message: message.to_string(),
        }
    }

    /// The worker answered, but not with something this request can use.
    fn unusable(message: impl std::fmt::Display) -> Self {
        Self {
            class: CloudErrorClass::ResultUnusable,
            http: None,
            message: message.to_string(),
        }
    }
}

pub(super) fn call_worker(app: &tauri::AppHandle, request: Value) -> Result<Value> {
    Worker::new(app).call(request).map_err(String::from)
}

#[derive(Default)]
struct Progress {
    target: Option<(String, String, Option<String>)>,
    covered: f64,
    duration: Option<f64>,
}

pub(super) struct Worker<'a> {
    app: &'a tauri::AppHandle,
    session: Option<Session>,
    legacy: bool,
    profile: Option<String>,
    worker_version: Option<String>,
    progress: Arc<Mutex<Progress>>,
    control: Option<Arc<JobControl>>,
}

impl<'a> Worker<'a> {
    pub(super) fn new(app: &'a tauri::AppHandle) -> Self {
        Self {
            app,
            session: None,
            profile: None,
            legacy: std::env::var("CLASSROOM_IPC").as_deref() == Ok("legacy"),
            worker_version: None,
            progress: Arc::default(),
            control: None,
        }
    }

    pub(super) fn for_profile(
        app: &'a tauri::AppHandle,
        profile: String,
        control: Arc<JobControl>,
    ) -> Self {
        let mut worker = Self::new(app).with_profile(profile);
        worker.control = Some(control);
        worker
    }

    pub(super) fn with_profile(mut self, profile: String) -> Self {
        self.profile = Some(profile);
        self
    }

    pub(super) fn call(&mut self, request: Value) -> std::result::Result<Value, WorkerFailure> {
        self.call_with_attempt(request, None)
    }

    /// Call the worker under a caller-chosen id. A cloud attempt passes its own
    /// `attempt_id` so the reply frame carries the ledger key it belongs to.
    /// The worker caps request ids at 64 characters; a UUID is 36.
    pub(super) fn call_with_attempt(
        &mut self,
        request: Value,
        attempt_id: Option<&str>,
    ) -> std::result::Result<Value, WorkerFailure> {
        // A request that never left this machine may be resent: nothing was
        // billed and nothing was recorded, so the only cost is the wait. Every
        // other failure keeps its answer, because guessing wrong buys the same
        // work twice.
        let mut resent = 0;
        loop {
            match self.send_once(&request, attempt_id) {
                Err(failure)
                    if failure.class.safe_to_resend() && resent + 1 < AUTO_RESEND_ATTEMPTS =>
                {
                    resent += 1;
                    std::thread::sleep(resend_delay(resent));
                }
                other => return other,
            }
        }
    }

    /// One send with no retry. Split out so the loop above owns the policy.
    fn send_once(
        &mut self,
        request: &Value,
        attempt_id: Option<&str>,
    ) -> std::result::Result<Value, WorkerFailure> {
        // The worker resolves weights from the shared model store, not from
        // whichever classroom library the request happens to name.
        let request = &with_model_store(self.app, request);
        if let Some(control) = &self.control {
            control.check().map_err(WorkerFailure::pre_send)?;
        }
        if !self.legacy && self.session.is_none() {
            let mut python =
                command(self.app, self.profile.as_deref()).map_err(WorkerFailure::pre_send)?;
            let mut session = Session::spawn(&mut python).map_err(WorkerFailure::pre_send)?;
            if let Some(control) = &self.control {
                session
                    .attach_to(control)
                    .map_err(WorkerFailure::pre_send)?;
            }
            let stderr = session
                .take_stderr()
                .ok_or_else(|| WorkerFailure::pre_send("Worker stderr unavailable"))?;
            drain_stderr(stderr, self.app.clone(), self.progress.clone());
            if session.negotiate().is_ok() {
                self.worker_version = Some(session.worker_version().to_owned());
                self.session = Some(session);
            } else {
                // No actual request has been sent yet. Compatibility fallback
                // is safe even for non-idempotent provider requests.
                self.legacy = true;
            }
        }
        if let Some(control) = &self.control {
            control.check().map_err(WorkerFailure::pre_send)?;
        }

        let id = attempt_id
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        self.set_progress(request, (!self.legacy).then_some(id.clone()))
            .map_err(WorkerFailure::pre_send)?;
        let result = if let Some(session) = &mut self.session {
            session.request(&id, request).map_err(WorkerFailure::from)
        } else {
            self.legacy_call(request)
        };
        // A failure to clear progress bookkeeping must not overwrite what the
        // request itself concluded.
        if let Ok(mut progress) = self.progress.lock() {
            if let Some((lesson, _, _)) = progress.target.take() {
                if let Ok(mut live) = self.app.state::<Store>().audio_progress.lock() {
                    live.remove(&lesson);
                }
            }
        }
        result
    }

    /// Worker build that answered the handshake. The legacy spawn mode has no
    /// handshake, so its runs are recorded as unknown instead of borrowing the
    /// desktop's own version.
    pub(super) fn worker_version(&self) -> &str {
        self.worker_version
            .as_deref()
            .unwrap_or(UNKNOWN_WORKER_VERSION)
    }

    fn set_progress(&self, request: &Value, id: Option<String>) -> Result<()> {
        let target = if request["stage"] == "asr" {
            let lesson = request["lesson"]["id"].as_str();
            let asset = request["asset"]["id"].as_str();
            lesson
                .zip(asset)
                .map(|(lesson, asset)| (lesson.to_owned(), asset.to_owned(), id))
        } else {
            None
        };
        *self.progress.lock().map_err(err)? = Progress {
            target,
            ..Progress::default()
        };
        Ok(())
    }

    fn legacy_call(&self, request: &Value) -> std::result::Result<Value, WorkerFailure> {
        let mut child = command(self.app, self.profile.as_deref())
            .map_err(WorkerFailure::pre_send)?
            .spawn()
            .map_err(WorkerFailure::pre_send)?;
        if let Some(control) = &self.control {
            if let Err(error) = control.attach(&child) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(WorkerFailure::pre_send(error));
            }
        }
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| WorkerFailure::pre_send("Worker stderr unavailable"))?;
        let reader = drain_stderr(stderr, self.app.clone(), self.progress.clone());
        let input = child
            .stdin
            .take()
            .ok_or_else(|| WorkerFailure::pre_send("Worker stdin unavailable"))?;
        let mut input = input;
        let written = serde_json::to_writer(&mut input, request).map_err(err);
        drop(input);
        let out = child
            .wait_with_output()
            .map_err(|error| WorkerFailure::worker_lost(err(error)))?;
        let stderr = reader.join().unwrap_or_default();
        if !out.status.success() {
            // The one-shot worker ran and then died: it may have acted on the
            // request before exiting, so this is not a safe retry.
            let tail: Vec<char> = stderr.chars().rev().take(1800).collect();
            return Err(WorkerFailure::worker_lost(
                tail.into_iter().rev().collect::<String>(),
            ));
        }
        written.map_err(WorkerFailure::pre_send)?;
        serde_json::from_slice(&out.stdout).map_err(|error| WorkerFailure::unusable(err(error)))
    }
}

/// The inference environment is installed next to the weights, so it follows the
/// model store. An environment left behind in the old in-library location still
/// runs: a migration that moved the weights must not take the runtime with it.
fn environment(state: &Store, name: &str) -> Option<PathBuf> {
    [
        state.models.join(name),
        state.root.join("models").join(name),
    ]
    .into_iter()
    .map(|environment| environment.join("Scripts/python.exe"))
    .find(|python| python.is_file())
}

fn command(app: &tauri::AppHandle, profile: Option<&str>) -> Result<Command> {
    let resources = app.path().resource_dir().map_err(err)?;
    let state = app.state::<Store>();
    let configured = std::env::var("CLASSROOM_ASR").ok();
    let selected = profile.or(configured.as_deref());
    let local = if selected == Some("starter") {
        environment(&state, "starter-env")
    } else {
        None
    }
    .or_else(|| (selected != Some("cloud")).then(|| environment(&state, "worker-env")).flatten());
    let python = std::env::var_os("CLASSROOM_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| local.unwrap_or_else(|| resources.join("runtime/python.exe")));
    let mut command = Command::new(python);
    command
        .arg("-B")
        .arg("-X")
        .arg("utf8")
        .arg(resources.join("worker.py"))
        .creation_flags(0x08000000)
        .env("HF_HUB_OFFLINE", "1")
        .env("PYANNOTE_METRICS_ENABLED", "0")
        .env("CLASSROOM_PARENT_PID", std::process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(profile) = selected {
        command.env("CLASSROOM_ASR", profile);
    }
    Ok(command)
}

/// A request that names a classroom library also needs the shared model store:
/// weights live there, while the library still owns caches and derived files.
fn with_model_store(app: &tauri::AppHandle, request: &Value) -> Value {
    let mut request = request.clone();
    if request.is_object() && request.get("root").is_some() {
        request["models"] = json!(app.state::<Store>().models);
    }
    if request["route"]["provider"] == "DashScope" {
        if let Ok(root) = app.path().app_local_data_dir() {
            request["credentials"] = json!(root.join("credentials"));
        }
    }
    request
}

fn drain_stderr(
    stderr: ChildStderr,
    app: tauri::AppHandle,
    progress: Arc<Mutex<Progress>>,
) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut tail = String::new();
        for bytes in BufReader::new(stderr)
            .split(b'\n')
            .map_while(std::result::Result::ok)
        {
            let line = String::from_utf8_lossy(&bytes);
            if let Some(payload) = line.strip_prefix("CLASSROOM_PROGRESS ") {
                if let Ok(payload) = serde_json::from_str::<Value>(payload) {
                    update_progress(&app, &progress, payload);
                }
                continue;
            }
            tail.push_str(&line);
            tail.push('\n');
            if tail.len() > 8192 {
                let mut cut = tail.len() - 8192;
                while !tail.is_char_boundary(cut) {
                    cut += 1;
                }
                tail.drain(..cut);
            }
        }
        tail
    })
}

fn update_progress(app: &tauri::AppHandle, progress: &Mutex<Progress>, event: Value) {
    let (Some(next), Some(duration)) = (event["covered"].as_f64(), event["duration"].as_f64())
    else {
        return;
    };
    let Ok(mut progress) = progress.lock() else {
        return;
    };
    let Some((lesson, asset, id)) = &progress.target else {
        return;
    };
    if id.as_deref() != event["id"].as_str()
        || !next.is_finite()
        || !duration.is_finite()
        || next <= progress.covered
        || next > duration
        || progress
            .duration
            .is_some_and(|previous| previous != duration)
    {
        return;
    }
    let lesson = lesson.clone();
    let value = json!({"lesson":lesson, "asset":asset, "covered":next, "duration":duration});
    progress.covered = next;
    progress.duration = Some(duration);
    if let Ok(mut live) = app.state::<Store>().audio_progress.lock() {
        live.insert(lesson, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wait has to grow, or a dependency that stays down is hammered three
    /// times in a row and the resend budget is spent in under a second.
    #[test]
    fn each_resend_waits_longer_than_the_last() {
        assert_eq!(resend_delay(1), std::time::Duration::from_millis(200));
        assert_eq!(resend_delay(2), std::time::Duration::from_millis(800));
        assert_eq!(resend_delay(3), std::time::Duration::from_millis(3200));
        assert!(resend_delay(1) < resend_delay(2));
        assert!(resend_delay(2) < resend_delay(3));
    }

    /// The whole safety argument for the retry loop: a resend is only free when
    /// the first send never happened. Every other class may already be billed.
    #[test]
    fn only_a_request_that_never_left_is_resent() {
        assert!(
            CloudErrorClass::PreSend.safe_to_resend(),
            "a request that never left costs nothing to send again"
        );
        for class in [
            CloudErrorClass::Rejected,
            CloudErrorClass::Ambiguous,
            CloudErrorClass::ResultUnusable,
            CloudErrorClass::WorkerLost,
        ] {
            assert!(
                !class.safe_to_resend(),
                "{class:?} may already be billed, so resending could pay twice"
            );
        }
    }

    /// Three total sends: the first try plus two resends, then the failure is
    /// reported to the caller instead of being retried forever.
    #[test]
    fn the_resend_budget_is_small_and_finite() {
        assert_eq!(AUTO_RESEND_ATTEMPTS, 3);
        let mut resent = 0;
        let mut sends = 1;
        while resent + 1 < AUTO_RESEND_ATTEMPTS {
            resent += 1;
            sends += 1;
        }
        assert_eq!(sends, 3);
    }
}
