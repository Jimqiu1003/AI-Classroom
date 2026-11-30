use super::{err, Result};
use classroom_storage::CloudErrorClass;
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, ChildStdin, Command},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

const VERSION: u64 = 2;

/// How long the worker may stay silent mid-request before it is treated as gone.
/// The worker sends a heartbeat every five seconds while a stage runs, so this is
/// four missed beats: long enough that a slow model load is not mistaken for a
/// crash, short enough that a hung worker is noticed while the user is still
/// watching.
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_FRAME: usize = 32 * 1024 * 1024;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(4);
/// A worker older than the versioned hello reports nothing about itself. An
/// honest unknown keeps the run record from claiming the desktop's version.
pub(super) const UNKNOWN_WORKER_VERSION: &str = "unknown";
const MAX_WORKER_VERSION: usize = 64;

/// A failed call, kept together with what the worker reported about where it
/// stopped. `message` stays human-readable for the existing `?` chains; the
/// class is what decides whether a cloud attempt may ever be resent.
#[derive(Debug)]
pub(super) struct FrameFailure {
    pub(super) class: CloudErrorClass,
    pub(super) http: Option<u16>,
    pub(super) message: String,
}

impl FrameFailure {
    pub(super) fn new(class: CloudErrorClass, http: Option<u16>, message: impl Into<String>) -> Self {
        Self {
            class,
            http,
            message: message.into(),
        }
    }

    /// Nothing was written, so nothing can have been billed.
    pub(super) fn pre_send(message: impl Into<String>) -> Self {
        Self::new(CloudErrorClass::PreSend, None, message)
    }

    /// The worker answered, but not with something this request can use.
    pub(super) fn result_unusable(message: impl Into<String>) -> Self {
        Self::new(CloudErrorClass::ResultUnusable, None, message)
    }

    /// The worker is gone; whether it had answered is unknowable from here.
    pub(super) fn worker_lost(message: impl Into<String>) -> Self {
        Self::new(CloudErrorClass::WorkerLost, None, message)
    }
}

/// Map a reported phase onto the only question that matters afterwards: may this
/// request be sent again without asking the user for more money.
fn classify(phase: Option<&str>, http: Option<u16>) -> CloudErrorClass {
    match phase {
        Some("pre_send") => CloudErrorClass::PreSend,
        // A refusal proves the provider answered instead of inferring; a 5xx does
        // not, so an unexpected status stays unresolved.
        Some("response") => match http {
            Some(code) if (300..500).contains(&code) => CloudErrorClass::Rejected,
            _ => CloudErrorClass::Ambiguous,
        },
        Some("response_partial") | Some("ambiguous") => CloudErrorClass::Ambiguous,
        Some("response_complete") | Some("result_unusable") => CloudErrorClass::ResultUnusable,
        // No phase: an older worker, or a stage that never goes near the network.
        // Unresolved is the only answer that cannot double-bill.
        _ => CloudErrorClass::Ambiguous,
    }
}

pub(super) struct Session {
    child: Child,
    input: Option<ChildStdin>,
    frames: Receiver<Result<Value>>,
    worker_version: String,
}

impl Session {
    pub(super) fn spawn(command: &mut Command) -> Result<Self> {
        let mut child = command.arg("--jsonl").spawn().map_err(err)?;
        let input = child.stdin.take().ok_or("Worker stdin unavailable")?;
        let stdout = child.stdout.take().ok_or("Worker stdout unavailable")?;
        let (tx, rx) = mpsc::sync_channel(2);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_frame(&mut reader) {
                    Ok(Some(frame)) => {
                        if tx.send(Ok(frame)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => return,
                    Err(error) => {
                        let _ = tx.send(Err(error));
                        return;
                    }
                }
            }
        });
        Ok(Self {
            child,
            input: Some(input),
            frames: rx,
            worker_version: UNKNOWN_WORKER_VERSION.to_owned(),
        })
    }

    pub(super) fn take_stderr(&mut self) -> Option<std::process::ChildStderr> {
        self.child.stderr.take()
    }

    pub(super) fn attach_to(&self, control: &super::job_control::JobControl) -> Result<()> {
        control.attach(&self.child)
    }

    pub(super) fn negotiate(&mut self) -> Result<()> {
        let hello = json!({"type": "hello", "version": VERSION});
        self.write(&hello)?;
        let response = self.frames.recv_timeout(STARTUP_TIMEOUT).map_err(err)??;
        self.worker_version = negotiated_version(&response)?;
        Ok(())
    }

    /// Worker build the handshake reported, or `unknown` for a legacy worker.
    pub(super) fn worker_version(&self) -> &str {
        &self.worker_version
    }

    pub(super) fn request(
        &mut self,
        id: &str,
        data: &Value,
    ) -> std::result::Result<Value, FrameFailure> {
        self.write(&json!({"type":"request", "version": VERSION, "id":id, "request":data}))
            .map_err(FrameFailure::pre_send)?;
        // A stage can legitimately run for minutes, so there is no fixed reply
        // deadline: the worker proves it is alive instead. Silence past the beat
        // budget means it stopped, and its answer cannot be recovered from here.
        loop {
            match self.frames.recv_timeout(HEARTBEAT_TIMEOUT) {
                Ok(Ok(frame)) if frame["type"] == "heartbeat" => continue,
                Ok(Ok(frame)) => {
                    return parse_response(frame, id);
                }
                Ok(Err(error)) => return Err(FrameFailure::result_unusable(error.to_string())),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Err(FrameFailure::worker_lost(
                        "Worker went silent while working, so its answer is unknown",
                    ));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(FrameFailure::worker_lost("Worker closed before responding"));
                }
            }
        }
    }

    fn write(&mut self, value: &Value) -> Result<()> {
        let frame = serde_json::to_vec(value).map_err(err)?;
        if frame.len() >= MAX_FRAME {
            return Err("Worker request exceeds the IPC frame limit".into());
        }
        let input = self.input.as_mut().ok_or("Worker input closed")?;
        input.write_all(&frame).map_err(err)?;
        input.write_all(b"\n").map_err(err)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        drop(self.input.take());
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return;
                }
            }
        }
    }
}

fn read_frame(reader: &mut impl BufRead) -> Result<Option<Value>> {
    let mut line = Vec::new();
    let bytes = reader
        .take((MAX_FRAME + 1) as u64)
        .read_until(b'\n', &mut line)
        .map_err(err)?;
    if bytes == 0 {
        return Ok(None);
    }
    if bytes > MAX_FRAME || line.last() != Some(&b'\n') {
        return Err("Worker sent an oversized or unterminated IPC frame".into());
    }
    serde_json::from_slice(&line).map(Some).map_err(err)
}

/// Accept any hello that speaks our type and version. Every other field is a
/// capability this desktop uses when it is present and ignores otherwise, so a
/// worker that predates the version report still negotiates successfully.
fn negotiated_version(response: &Value) -> Result<String> {
    if response["type"] != "hello" || response["version"] != VERSION {
        return Err("Worker IPC handshake is not compatible".into());
    }
    let version = response["worker_version"]
        .as_str()
        .map(str::trim)
        .filter(|version| !version.is_empty() && version.len() <= MAX_WORKER_VERSION);
    Ok(version.unwrap_or(UNKNOWN_WORKER_VERSION).to_owned())
}

fn parse_response(response: Value, id: &str) -> std::result::Result<Value, FrameFailure> {
    if response["id"] != id || response["version"] != VERSION {
        return Err(FrameFailure::result_unusable(
            "Worker IPC response does not match the active request",
        ));
    }
    match response["type"].as_str() {
        Some("result") => response
            .get("data")
            .cloned()
            .ok_or_else(|| FrameFailure::result_unusable("Worker result has no data")),
        Some("error") => Err(FrameFailure::new(
            classify(
                response["phase"].as_str(),
                response["http"].as_u64().and_then(|code| u16::try_from(code).ok()),
            ),
            response["http"]
                .as_u64()
                .and_then(|code| u16::try_from(code).ok()),
            response["message"]
                .as_str()
                .unwrap_or("Worker request failed"),
        )),
        _ => Err(FrameFailure::result_unusable(
            "Unexpected Worker IPC response",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_correlated_versioned_responses_and_accepts_null() {
        let frame = json!({"type":"result","version": VERSION,"id":"a","data":null});
        assert!(parse_response(frame.clone(), "b").is_err());
        assert_eq!(parse_response(frame, "a").unwrap(), Value::Null);
        assert!(
            parse_response(json!({"type":"result","version": VERSION - 1,"id":"a","data":1}), "a")
                .is_err()
        );
        let failure =
            parse_response(json!({"type":"error","version": VERSION,"id":"a","message":"failed"}), "a")
                .unwrap_err();
        assert_eq!(failure.message, "failed");
        // A worker that reports no phase cannot prove anything either way.
        assert_eq!(failure.class, CloudErrorClass::Ambiguous);
        assert_eq!(failure.http, None);
    }

    /// The phase a worker reports decides whether a cloud request may ever be
    /// resent, so every phase in the protocol has one expected answer.
    #[test]
    fn a_reported_phase_decides_whether_the_request_may_be_resent() {
        for (phase, http, expected) in [
            (Some("pre_send"), None, CloudErrorClass::PreSend),
            (Some("response"), Some(401), CloudErrorClass::Rejected),
            (Some("response"), Some(429), CloudErrorClass::Rejected),
            (Some("response"), Some(302), CloudErrorClass::Rejected),
            (Some("response"), Some(503), CloudErrorClass::Ambiguous),
            (Some("ambiguous"), None, CloudErrorClass::Ambiguous),
            (Some("response_partial"), None, CloudErrorClass::Ambiguous),
            (Some("response_complete"), None, CloudErrorClass::ResultUnusable),
            (Some("result_unusable"), None, CloudErrorClass::ResultUnusable),
            (None, None, CloudErrorClass::Ambiguous),
            (Some("something_new"), None, CloudErrorClass::Ambiguous),
        ] {
            assert_eq!(classify(phase, http), expected, "phase {phase:?} http {http:?}");
        }
    }

    #[test]
    fn a_timeout_on_a_status_line_and_a_dead_worker_both_stay_unresolved() {
        let timed_out = parse_response(
            json!({"type":"error","version": VERSION,"id":"a","message":"请求超时","phase":"ambiguous"}),
            "a",
        )
        .unwrap_err();
        assert_eq!(timed_out.class, CloudErrorClass::Ambiguous);
        assert!(!timed_out.class.safe_to_resend());
        assert_eq!(
            timed_out.class.terminal_state(),
            classroom_storage::CloudAttemptState::Unknown
        );

        let refused = parse_response(
            json!({"type":"error","version": VERSION,"id":"a","message":"no key","phase":"pre_send"}),
            "a",
        )
        .unwrap_err();
        assert_eq!(refused.class, CloudErrorClass::PreSend);
        assert!(refused.class.safe_to_resend());
    }

    #[test]
    fn an_answered_but_unusable_result_is_not_treated_as_unsent() {
        for response in [
            json!({"type":"result","version": VERSION,"id":"a"}),
            json!({"type":"result","version": VERSION - 1,"id":"a","data":1}),
            json!({"type":"greeting","version": VERSION,"id":"a"}),
        ] {
            let failure = parse_response(response, "a").unwrap_err();
            assert_eq!(failure.class, CloudErrorClass::ResultUnusable);
            assert!(!failure.class.safe_to_resend());
        }
    }

    #[test]
    fn rejects_truncated_frames() {
        assert!(read_frame(&mut b"{}"[..].as_ref()).is_err());
        assert_eq!(
            read_frame(&mut b"{}\n"[..].as_ref()).unwrap(),
            Some(json!({}))
        );
    }

    #[test]
    fn a_worker_that_reports_a_version_hands_that_version_to_the_desktop() {
        let response =
            json!({"type":"hello","version": VERSION,"worker_version":"2.1.0-rc.1","note_schema":2});
        assert_eq!(negotiated_version(&response).unwrap(), "2.1.0-rc.1");
    }

    #[test]
    fn a_worker_without_a_version_still_negotiates_and_reports_unknown() {
        // A worker that predates the version report speaks only the old hello.
        let legacy = json!({"type":"hello","version": VERSION});
        assert_eq!(negotiated_version(&legacy).unwrap(), UNKNOWN_WORKER_VERSION);

        // Unknown shapes of the optional field must never fail the handshake.
        for version in [json!(""), json!("   "), json!(7), json!(null)] {
            let response = json!({"type":"hello","version": VERSION,"worker_version":version});
            assert_eq!(
                negotiated_version(&response).unwrap(),
                UNKNOWN_WORKER_VERSION
            );
        }
        // A future worker may add fields this desktop does not know yet.
        let extended = json!({"type":"hello","version": VERSION,"note_schema":9,"capabilities":["x"]});
        assert_eq!(
            negotiated_version(&extended).unwrap(),
            UNKNOWN_WORKER_VERSION
        );

        assert!(negotiated_version(&json!({"type":"hello","version": VERSION - 1})).is_err());
        assert!(negotiated_version(&json!({"type":"result","version": VERSION})).is_err());
    }

    /// The real bundled worker, started the way the desktop starts it.
    fn bundled_worker() -> Session {
        use std::{path::Path, process::Stdio};

        let desktop = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut command = Command::new(desktop.join("runtime/python.exe"));
        command
            .arg(desktop.join("../../../workers/ai/worker.py"))
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        Session::spawn(&mut command).unwrap()
    }

    /// The version the worker package declares for itself.
    fn declared_worker_version() -> String {
        std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../workers/ai/pyproject.toml"),
        )
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("version = "))
        .map(|value| value.trim_matches('"').to_owned())
        .expect("workers/ai/pyproject.toml declares a version")
    }

    #[test]
    fn bundled_worker_reports_the_version_its_package_declares() {
        let mut worker = bundled_worker();
        worker.negotiate().unwrap();
        assert_ne!(worker.worker_version(), UNKNOWN_WORKER_VERSION);
        assert_eq!(worker.worker_version(), declared_worker_version());
    }

    #[test]
    fn bundled_worker_reuses_a_real_jsonl_process_after_a_request_error() {
        let mut worker = bundled_worker();
        worker.negotiate().unwrap();
        assert!(worker.request("error", &json!({})).is_err());
        let diagnostics = worker
            .request(
                "next",
                &json!({"stage":"diagnostics", "root":std::env::temp_dir(), "cloud":true}),
            )
            .unwrap();
        assert!(diagnostics["models"].is_array());
    }

    /// A stage can run for minutes, so the worker proves it is alive instead of
    /// the desktop guessing with a fixed deadline. Heartbeats must not be mistaken
    /// for the answer.
    #[test]
    fn heartbeats_keep_a_request_open_until_its_answer_arrives() {
        use std::{path::Path, process::Stdio};

        let script = "import json,sys,time\n\
             print(json.dumps({'type':'hello','version':2,'worker_version':'beat'}),flush=True)\n\
             sys.stdin.readline()\n\
             for _ in range(2):\n\
             \x20   print(json.dumps({'type':'heartbeat','version':2,'id':'a'}),flush=True)\n\
             \x20   time.sleep(0.05)\n\
             print(json.dumps({'type':'result','version':2,'id':'a','data':{'ok':True}}),flush=True)\n";
        let desktop = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut command = Command::new(desktop.join("runtime/python.exe"));
        command
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut worker = Session::spawn(&mut command).unwrap();
        worker.negotiate().unwrap();

        let answer = worker.request("a", &json!({})).unwrap();
        assert_eq!(answer["ok"], true);
    }

    /// A worker that dies after taking a request may already have reached the
    /// provider, so the outcome cannot be read as a failure to repeat.
    #[test]
    fn a_worker_that_dies_after_accepting_a_request_leaves_it_unresolved() {
        use std::{path::Path, process::Stdio};

        let script = "import json,os,sys\n\
             print(json.dumps({'type':'hello','version':2,'worker_version':'synthetic'}),flush=True)\n\
             sys.stdin.readline()\n\
             os._exit(1)\n";
        let desktop = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut command = Command::new(desktop.join("runtime/python.exe"));
        command
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut worker = Session::spawn(&mut command).unwrap();
        worker.negotiate().unwrap();

        let failure = worker
            .request("x", &json!({"stage":"diagnostics","root":std::env::temp_dir()}))
            .unwrap_err();
        assert_eq!(failure.class, CloudErrorClass::WorkerLost);
        assert!(!failure.class.safe_to_resend());
        assert_eq!(
            failure.class.terminal_state(),
            classroom_storage::CloudAttemptState::Unknown
        );
    }
}
