use super::{err, library, Result, Store};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    mem::size_of,
    os::windows::process::CommandExt,
    path::Path,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::Manager;
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::GetSystemTimes,
    },
};

const MIB: u64 = 1024 * 1024;

#[derive(Default)]
pub(super) struct ResourceManager {
    pressured: bool,
    last_cpu: Option<(u64, u64)>,
}

impl ResourceManager {
    pub(super) fn admits_work(&mut self, root: &Path) -> bool {
        self.observe_memory(root, read_memory());
        !self.pressured
    }

    fn observe_memory(&mut self, root: &Path, memory: Option<(u64, u64)>) {
        let previous = self.pressured;
        self.update_pressure(memory);
        if previous != self.pressured {
            let action = if self.pressured {
                "admission_paused"
            } else {
                "admission_resumed"
            };
            if let Err(error) = record_action(root, action, None) {
                eprintln!("Could not record resource action: {error}");
            }
        }
    }

    fn update_pressure(&mut self, memory: Option<(u64, u64)>) {
        if let Some((total, available)) = memory {
            // Hysteresis prevents a busy system from repeatedly reopening the queue.
            let enter = (2_048 * MIB).min(total / 12);
            let leave = (3_072 * MIB).min(total / 8);
            self.pressured = if self.pressured {
                available < leave
            } else {
                available < enter
            };
        }
    }

    fn cpu_percent(&mut self) -> Option<f64> {
        let current = read_cpu()?;
        let previous = self.last_cpu.replace(current)?;
        let elapsed = current.0.checked_sub(previous.0)?;
        let idle = current.1.checked_sub(previous.1)?;
        (elapsed > 0 && idle <= elapsed).then(|| 100.0 * (elapsed - idle) as f64 / elapsed as f64)
    }
}

fn history_path(root: &Path) -> std::path::PathBuf {
    root.join("resource-optimization.json")
}

fn read_history(root: &Path) -> Result<Vec<Value>> {
    library::read_json(&history_path(root))?
        .map(|value| serde_json::from_value(value).map_err(err))
        .transpose()
        .map(Option::unwrap_or_default)
}

fn record_action(root: &Path, action: &str, removed: Option<usize>) -> Result<()> {
    let mut history = read_history(root)?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(err)?
        .as_secs();
    history.push(json!({"time":timestamp,"action":action,"removed":removed}));
    let excess = history.len().saturating_sub(32);
    history.drain(..excess);
    library::write_json(&history_path(root), &json!(history))
}

fn read_memory() -> Option<(u64, u64)> {
    let mut counters = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..MEMORYSTATUSEX::default()
    };
    // Windows fills a correctly sized caller-owned MEMORYSTATUSEX.
    let valid = unsafe { GlobalMemoryStatusEx(&mut counters) } != 0;
    (valid && counters.ullTotalPhys > 0).then_some((counters.ullTotalPhys, counters.ullAvailPhys))
}

fn read_cpu() -> Option<(u64, u64)> {
    let (mut idle, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // Windows writes idle, kernel and user time to distinct initialized counters.
    let valid = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } != 0;
    let value =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    valid.then_some((value(kernel) + value(user), value(idle)))
}

fn parse_gpu(output: &str) -> Vec<Value> {
    output
        .lines()
        .filter_map(|line| {
            let (total, used) = line.split_once(',')?;
            let total: u64 = total.trim().parse().ok()?;
            let used: u64 = used.trim().parse().ok()?;
            (total > 0 && used <= total).then(|| json!({"total_mib":total, "used_mib":used}))
        })
        .collect()
}

fn gpu_sample() -> Vec<Value> {
    let Ok(output) = Command::new("nvidia-smi")
        .args([
            "--query-gpu=memory.total,memory.used",
            "--format=csv,noheader,nounits",
        ])
        .creation_flags(0x08000000)
        .output()
    else {
        return Vec::new();
    };
    if output.status.success() {
        parse_gpu(&String::from_utf8_lossy(&output.stdout))
    } else {
        Vec::new()
    }
}

#[tauri::command]
pub(super) async fn resource_status(app: tauri::AppHandle) -> Result<Value> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        let memory = read_memory();
        let (cpu_percent, pressured, history) = {
            let mut resources = state.resources.lock().map_err(err)?;
            resources.observe_memory(&state.root, memory);
            (
                resources.cpu_percent(),
                resources.pressured,
                read_history(&state.root).ok(),
            )
        };
        let ram = memory.map(|(total, available)| {
            json!({
                "total_mib":total / MIB, "available_mib":available / MIB
            })
        });
        // A provider-answered stage releases its lane, so the lock alone no longer
        // says whether a lesson is running. The live job registry does; the lock
        // still covers the window where a command holds a lane directly.
        let running = !state.running_jobs.lock().map_err(err)?.is_empty();
        let full_active = running || state.gpu.try_lock().is_err();
        let starter_active = running || state.cpu.try_lock().is_err();
        Ok(json!({
            "ram":ram, "cpu_percent":cpu_percent, "gpu":gpu_sample(),
            "automatic":true, "pressure":pressured,
            "full_active":full_active, "starter_active":starter_active, "history":history
        }))
    })
    .await
    .map_err(err)?
}

#[tauri::command]
pub(super) async fn optimize_resources(app: tauri::AppHandle) -> Result<Value> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        let (Ok(_gpu), Ok(_cpu)) = (state.gpu.try_lock(), state.cpu.try_lock()) else {
            return optimize_outcome(&state, None);
        };
        let db = state.db.lock().map_err(err)?;
        if db
            .query_row("SELECT EXISTS(SELECT 1 FROM jobs)", [], |row| {
                row.get::<_, bool>(0)
            })
            .map_err(err)?
        {
            return optimize_outcome(&state, None);
        }
        let removed = classroom_storage::prune_stage_cache(&state.root, &HashSet::new())?;
        optimize_outcome(&state, Some(removed))
    })
    .await
    .map_err(err)?
}

fn optimize_outcome(state: &Store, removed: Option<usize>) -> Result<Value> {
    let _resources = state.resources.lock().map_err(err)?;
    let action = if removed.is_some() {
        "cache_pruned"
    } else {
        "cleanup_deferred"
    };
    let recorded = record_action(&state.root, action, removed).is_ok();
    Ok(
        json!({"removed":removed.unwrap_or_default(),"deferred":removed.is_none(),"recorded":recorded}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_blocks_admission_until_a_distinct_recovery_threshold() {
        let mut resources = ResourceManager::default();
        let total = 32 * 1024 * MIB;
        resources.update_pressure(Some((total, 1_800 * MIB)));
        assert!(resources.pressured);
        resources.update_pressure(Some((total, 2_350 * MIB)));
        assert!(resources.pressured);
        resources.update_pressure(Some((total, 3_500 * MIB)));
        assert!(!resources.pressured);
    }

    #[test]
    fn parses_only_valid_gpu_measurements() {
        let values = parse_gpu("8192, 512\nnot supported\n4096, 5000\n");
        assert_eq!(values, vec![json!({"total_mib":8192, "used_mib":512})]);
    }

    #[test]
    fn persists_transition_and_retains_recent_actions() {
        let root =
            std::env::temp_dir().join(format!("classroom-resource-test-{}", uuid::Uuid::new_v4()));
        let mut manager = ResourceManager::default();
        manager.observe_memory(&root, Some((16_384 * MIB, 1_000 * MIB)));
        manager.observe_memory(&root, Some((16_384 * MIB, 3_000 * MIB)));
        let history = read_history(&root).unwrap();
        assert_eq!(history[0]["action"], "admission_paused");
        assert_eq!(history[1]["action"], "admission_resumed");
        for entry in 0..33 {
            record_action(&root, "cache_pruned", Some(entry)).unwrap();
        }
        let history = read_history(&root).unwrap();
        assert_eq!(history.len(), 32);
        assert_eq!(history[0]["removed"], 1);
        assert_eq!(history[31]["removed"], 32);
        std::fs::remove_file(history_path(&root)).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
