use super::{err, Result, Store};
use serde_json::Value;
use std::{path::PathBuf, process::Command};
use tauri::Manager;

pub(super) fn call_worker(app: &tauri::AppHandle, request: Value) -> Result<Value> {
    use std::io::{BufRead, BufReader, Write};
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
    let progress_ids = if request["stage"] == "asr" {
        request["lesson"]["id"]
            .as_str()
            .zip(request["asset"]["id"].as_str())
            .map(|(lesson, asset)| (lesson.to_owned(), asset.to_owned()))
    } else {
        None
    };
    let stderr = child.stderr.take().ok_or("Worker stderr unavailable")?;
    let handle = app.clone();
    let reader = std::thread::spawn(move || {
        let mut tail = String::new();
        let mut covered = 0.0;
        let mut expected_duration = None;
        for line in BufReader::new(stderr)
            .split(b'\n')
            .map_while(std::result::Result::ok)
        {
            let line = String::from_utf8_lossy(&line);
            if let Some(payload) = line.strip_prefix("CLASSROOM_PROGRESS ") {
                if let (Some((lesson, asset)), Ok(progress)) =
                    (&progress_ids, serde_json::from_str::<Value>(payload))
                {
                    if let (Some(next), Some(duration)) =
                        (progress["covered"].as_f64(), progress["duration"].as_f64())
                    {
                        if next.is_finite()
                            && duration.is_finite()
                            && next > covered
                            && next <= duration
                            && expected_duration.is_none_or(|old| old == duration)
                        {
                            covered = next;
                            expected_duration = Some(duration);
                            if let Ok(mut live) = handle.state::<Store>().audio_progress.lock() {
                                *live = Some(
                                    serde_json::json!({"lesson":lesson,"asset":asset,"covered":covered,"duration":duration}),
                                );
                            }
                        }
                    }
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
    });
    let out = child.wait_with_output();
    let stderr = reader.join().unwrap_or_default();
    if request["stage"] == "asr" {
        *state.audio_progress.lock().map_err(err)? = None;
    }
    let out = out.map_err(err)?;
    if !out.status.success() {
        let tail: Vec<char> = stderr.chars().rev().take(1800).collect();
        return Err(tail.into_iter().rev().collect());
    }
    serde_json::from_slice(&out.stdout).map_err(err)
}
