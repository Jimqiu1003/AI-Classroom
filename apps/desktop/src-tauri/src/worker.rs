use super::{
    err,
    ipc::{Session, UNKNOWN_WORKER_VERSION},
    job_control::JobControl,
    Result, Store,
};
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

pub(super) fn call_worker(app: &tauri::AppHandle, request: Value) -> Result<Value> {
    Worker::new(app).call(request)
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
        let mut worker = Self::new(app);
        worker.profile = Some(profile);
        worker.control = Some(control);
        worker
    }

    pub(super) fn call(&mut self, request: Value) -> Result<Value> {
        if let Some(control) = &self.control {
            control.check()?;
        }
        if !self.legacy && self.session.is_none() {
            let mut session = Session::spawn(&mut command(self.app, self.profile.as_deref())?)?;
            if let Some(control) = &self.control {
                session.attach_to(control)?;
            }
            let stderr = session.take_stderr().ok_or("Worker stderr unavailable")?;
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
            control.check()?;
        }

        let id = uuid::Uuid::new_v4().to_string();
        self.set_progress(&request, (!self.legacy).then_some(id.clone()))?;
        let result = if let Some(session) = &mut self.session {
            session.request(&id, &request)
        } else {
            self.legacy_call(&request)
        };
        let mut progress = self.progress.lock().map_err(err)?;
        if let Some((lesson, _, _)) = progress.target.take() {
            self.app
                .state::<Store>()
                .audio_progress
                .lock()
                .map_err(err)?
                .remove(&lesson);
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

    fn legacy_call(&self, request: &Value) -> Result<Value> {
        let mut child = command(self.app, self.profile.as_deref())?
            .spawn()
            .map_err(err)?;
        if let Some(control) = &self.control {
            if let Err(error) = control.attach(&child) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
        let stderr = child.stderr.take().ok_or("Worker stderr unavailable")?;
        let reader = drain_stderr(stderr, self.app.clone(), self.progress.clone());
        let input = child.stdin.take().ok_or("Worker stdin unavailable")?;
        let mut input = input;
        let written = serde_json::to_writer(&mut input, request).map_err(err);
        drop(input);
        let out = child.wait_with_output().map_err(err)?;
        let stderr = reader.join().unwrap_or_default();
        if !out.status.success() {
            let tail: Vec<char> = stderr.chars().rev().take(1800).collect();
            return Err(tail.into_iter().rev().collect());
        }
        written?;
        serde_json::from_slice(&out.stdout).map_err(err)
    }
}

fn command(app: &tauri::AppHandle, profile: Option<&str>) -> Result<Command> {
    let resources = app.path().resource_dir().map_err(err)?;
    let state = app.state::<Store>();
    let full = state.root.join("models/worker-env/Scripts/python.exe");
    let starter = state.root.join("models/starter-env/Scripts/python.exe");
    let configured = std::env::var("CLASSROOM_ASR").ok();
    let selected = profile.or(configured.as_deref());
    let local = if selected == Some("starter") && starter.is_file() {
        starter
    } else {
        full
    };
    let python = std::env::var_os("CLASSROOM_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if local.is_file() {
                local
            } else {
                resources.join("runtime/python.exe")
            }
        });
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
