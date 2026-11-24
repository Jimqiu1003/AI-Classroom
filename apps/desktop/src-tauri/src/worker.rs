use super::{err, Result, Store};
use serde_json::Value;
use std::{path::PathBuf, process::Command};
use tauri::Manager;

pub(super) fn call_worker(app: &tauri::AppHandle, request: Value) -> Result<Value> {
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    let script = app.path().resource_dir().map_err(err)?.join("worker.py");
    let state = app.state::<Store>();
    let local = state.root.join("models/worker-env/Scripts/python.exe");
    let python = std::env::var_os("CLASSROOM_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if local.is_file() {
                local
            } else {
                script.parent().unwrap().join("runtime/python.exe")
            }
        });
    let mut child = Command::new(python)
        .arg("-X")
        .arg("utf8")
        .arg(script)
        .creation_flags(0x08000000)
        .env("HF_HUB_OFFLINE", "1")
        .env("PYANNOTE_METRICS_ENABLED", "0")
        .env("CLASSROOM_PARENT_PID", std::process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(err)?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(request.to_string().as_bytes())
        .map_err(err)?;
    let out = child.wait_with_output().map_err(err)?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr)
            .chars()
            .rev()
            .take(1800)
            .collect::<String>()
            .chars()
            .rev()
            .collect());
    }
    serde_json::from_slice(&out.stdout).map_err(err)
}
