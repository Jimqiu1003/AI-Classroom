use super::{err, Result};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, ChildStdin, Command},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

const VERSION: u64 = 1;
const MAX_FRAME: usize = 32 * 1024 * 1024;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(4);
/// A worker older than the versioned hello reports nothing about itself. An
/// honest unknown keeps the run record from claiming the desktop's version.
pub(super) const UNKNOWN_WORKER_VERSION: &str = "unknown";
const MAX_WORKER_VERSION: usize = 64;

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

    pub(super) fn request(&mut self, id: &str, data: &Value) -> Result<Value> {
        self.write(&json!({"type":"request", "version": VERSION, "id":id, "request":data}))?;
        let response = self
            .frames
            .recv()
            .map_err(|_| "Worker closed before responding")??;
        parse_response(response, id)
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

fn parse_response(response: Value, id: &str) -> Result<Value> {
    if response["id"] != id || response["version"] != VERSION {
        return Err("Worker IPC response does not match the active request".into());
    }
    match response["type"].as_str() {
        Some("result") => response
            .get("data")
            .cloned()
            .ok_or("Worker result has no data".into()),
        Some("error") => Err(response["message"]
            .as_str()
            .unwrap_or("Worker request failed")
            .to_owned()),
        _ => Err("Unexpected Worker IPC response".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_correlated_versioned_responses_and_accepts_null() {
        let frame = json!({"type":"result","version":1,"id":"a","data":null});
        assert!(parse_response(frame.clone(), "b").is_err());
        assert_eq!(parse_response(frame, "a").unwrap(), Value::Null);
        assert!(
            parse_response(json!({"type":"result","version":2,"id":"a","data":1}), "a").is_err()
        );
        assert_eq!(
            parse_response(
                json!({"type":"error","version":1,"id":"a","message":"failed"}),
                "a"
            )
            .unwrap_err(),
            "failed"
        );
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
            json!({"type":"hello","version":1,"worker_version":"2.0.0rc1","note_schema":2});
        assert_eq!(negotiated_version(&response).unwrap(), "2.0.0rc1");
    }

    #[test]
    fn a_worker_without_a_version_still_negotiates_and_reports_unknown() {
        // A worker that predates the version report speaks only the old hello.
        let legacy = json!({"type":"hello","version":1});
        assert_eq!(negotiated_version(&legacy).unwrap(), UNKNOWN_WORKER_VERSION);

        // Unknown shapes of the optional field must never fail the handshake.
        for version in [json!(""), json!("   "), json!(7), json!(null)] {
            let response = json!({"type":"hello","version":1,"worker_version":version});
            assert_eq!(
                negotiated_version(&response).unwrap(),
                UNKNOWN_WORKER_VERSION
            );
        }
        // A future worker may add fields this desktop does not know yet.
        let extended = json!({"type":"hello","version":1,"note_schema":9,"capabilities":["x"]});
        assert_eq!(
            negotiated_version(&extended).unwrap(),
            UNKNOWN_WORKER_VERSION
        );

        assert!(negotiated_version(&json!({"type":"hello","version":2})).is_err());
        assert!(negotiated_version(&json!({"type":"result","version":1})).is_err());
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
}
