use super::*;
use std::{
    io::{BufRead, Read},
    sync::{Mutex, OnceLock},
};
use tauri::Emitter;
use windows_sys::Win32::Security::Credentials::{
    CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
};

const GATED: &str = "speaker-diarization-community-1";
const HF_CREDENTIAL: &str = "AI Classroom/Hugging Face/model-download";

fn builtins() -> &'static [Manifest] {
    static BUILTINS: OnceLock<Vec<Manifest>> = OnceLock::new();
    BUILTINS.get_or_init(|| {
        serde_json::from_str(include_str!("catalog.json")).expect("invalid bundled model catalog")
    })
}

fn read_token() -> Option<String> {
    let target: Vec<u16> = HF_CREDENTIAL.encode_utf16().chain(Some(0)).collect();
    let mut credential = std::ptr::null_mut();
    // CredReadW owns the returned allocation until CredFree.
    unsafe {
        if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) == 0 {
            return None;
        }
        let entry = &*credential;
        let token = if entry.CredentialBlob.is_null() || entry.CredentialBlobSize == 0 {
            None
        } else {
            let blob =
                std::slice::from_raw_parts(entry.CredentialBlob, entry.CredentialBlobSize as usize);
            String::from_utf8(blob.to_vec())
                .ok()
                .filter(|token| token_ok(token))
        };
        CredFree(credential.cast());
        token
    }
}

fn token_ok(token: &str) -> bool {
    (12..=256).contains(&token.len())
        && token.starts_with("hf_")
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[tauri::command]
pub(crate) fn save_model_download_token(token: String) -> Result<()> {
    let mut token = token.trim().as_bytes().to_vec();
    if !std::str::from_utf8(&token).is_ok_and(token_ok) {
        return Err("请输入 Hugging Face 的只读访问令牌".into());
    }
    let mut target: Vec<u16> = HF_CREDENTIAL.encode_utf16().chain(Some(0)).collect();
    let mut entry = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: token.len() as u32,
        CredentialBlob: token.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // The target and blob live through the synchronous Windows credential write.
    let saved = unsafe { CredWriteW(&mut entry, 0) };
    token.fill(0);
    if saved == 0 {
        Err("无法保存到 Windows 凭据管理器".into())
    } else {
        Ok(())
    }
}

pub(super) fn download_token(manifest: &Manifest) -> Result<Option<String>> {
    // Only the exact bundled file list may use the stored token.
    if manifest.id == GATED && builtins().contains(manifest) {
        return read_token()
            .map(Some)
            .ok_or_else(|| "请在模型下载器中保存 Hugging Face 令牌后继续下载".into());
    }
    Ok(None)
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mode {
    Local,
    Hybrid,
    Cloud,
}

fn required(mode: Mode, profile: &str) -> Result<Vec<&'static Manifest>> {
    let ids: &[&str] = match (mode, profile) {
        (Mode::Cloud, _) => &[],
        (_, "starter") => &["faster-whisper-small.en"],
        (_, "whisper") => &[GATED, "faster-whisper-large-v3"],
        (_, "qwen") => &[GATED, "Qwen3-ASR-1.7B", "Qwen3-ForcedAligner-0.6B"],
        _ => return Err("课堂处理配置无效".into()),
    };
    ids.iter()
        .map(|id| {
            builtins()
                .iter()
                .find(|manifest| manifest.id == *id)
                .ok_or_else(|| format!("模型目录缺少 {id}"))
        })
        .collect()
}

#[derive(Serialize)]
struct Item {
    id: &'static str,
    version: &'static str,
    state: &'static str,
    bytes: u64,
    remaining: u64,
}

fn read_file_size(path: &Path) -> u64 {
    fs::symlink_metadata(path)
        .ok()
        .filter(|meta| meta.is_file() && !is_link(meta))
        .map_or(0, |meta| meta.len())
}

fn model_available(models: &Path, manifest: &Manifest) -> bool {
    let active = models.join(".active").join(format!("{}.json", manifest.id));
    let files_present = |root: &Path, definition: &Manifest| {
        let unsharded = manifest.id == "Qwen3-ASR-1.7B"
            && read_file_size(&root.join("model.safetensors")) >= 1024;
        definition.files.iter().all(|f| {
            if unsharded
                && f.path.to_str().is_some_and(|name| {
                    name == "model.safetensors.index.json" || name.starts_with("model-000")
                })
            {
                return true;
            }
            let size = read_file_size(&root.join(&f.path));
            size >= if f
                .path
                .extension()
                .is_some_and(|ext| ext == "safetensors" || ext == "bin")
            {
                1024
            } else {
                1
            }
        })
    };
    if active.exists() {
        let Ok(file) = plain_file(&active) else {
            return false;
        };
        let Ok(value) = serde_json::from_reader::<_, Value>(BufReader::new(file)) else {
            return false;
        };
        let Some(version) = value["version"]
            .as_str()
            .filter(|version| version_ok(version))
        else {
            return false;
        };
        let root = installed_directory(models, &manifest.id, version);
        return Manifest::load(&root.join(MANIFEST)).is_ok_and(|definition| {
            definition.id == manifest.id
                && definition.version == version
                && definition
                    .files
                    .iter()
                    .all(|f| read_file_size(&root.join(&f.path)) == f.bytes)
                && verify_model_layout(&root, &definition).is_ok()
        });
    }
    files_present(&models.join(&manifest.id), manifest)
}

fn inspect(models: &Path, manifest: &'static Manifest) -> Result<Item> {
    let bytes = manifest.validate()?;
    let installed = installed_directory(models, &manifest.id, &manifest.version);
    let (state, remaining) = if model_available(models, manifest) {
        ("available", 0)
    } else if Manifest::load(&installed.join(MANIFEST))
        .is_ok_and(|definition| definition == *manifest)
        && manifest
            .files
            .iter()
            .all(|f| read_file_size(&installed.join(&f.path)) == f.bytes)
    {
        ("verified", 0)
    } else if installed.exists() {
        ("damaged", 0)
    } else {
        let job = job_directory(models, &manifest.id, &manifest.version)?;
        let received = if Manifest::load(&job.join(MANIFEST))
            .is_ok_and(|definition| definition == *manifest)
        {
            manifest
                .files
                .iter()
                .map(|f| {
                    let ready = read_file_size(&job.join("contents").join(&f.path));
                    let partial = read_file_size(&job.join("partial").join(&f.path));
                    ready.max(partial).min(f.bytes)
                })
                .sum()
        } else {
            0
        };
        ("needed", bytes - received)
    };
    Ok(Item {
        id: &manifest.id,
        version: &manifest.version,
        state,
        bytes,
        remaining,
    })
}

#[derive(Serialize)]
pub(crate) struct Plan {
    items: Vec<Item>,
    remaining: u64,
    free_bytes: Option<u64>,
    token_needed: bool,
    ollama_needed: bool,
    pending_folder: bool,
}

fn plan(models: &Path, mode: Mode, profile: &str) -> Result<Plan> {
    let mut items = Vec::new();
    for manifest in required(mode, profile)? {
        items.push(inspect(models, manifest)?);
    }
    let token_needed = items
        .iter()
        .any(|item| item.id == GATED && item.state == "needed")
        && read_token().is_none();
    let ollama_needed = matches!(mode, Mode::Local) && profile != "starter";
    Ok(Plan {
        remaining: items.iter().map(|item| item.remaining).sum(),
        free_bytes: if items.is_empty() {
            None
        } else {
            free_bytes(models)
        },
        token_needed,
        ollama_needed,
        pending_folder: false,
        items,
    })
}

#[tauri::command]
pub(crate) fn model_setup(state: State<Store>, mode: Mode, profile: String) -> Result<Plan> {
    let profile = resolve_profile(&profile);
    let mut result = plan(&state.models, mode, &profile)?;
    result.pending_folder = model_store_change_pending(&state)?;
    Ok(result)
}

#[tauri::command]
pub(crate) async fn install_model_setup(
    app: tauri::AppHandle,
    mode: Mode,
    profile: String,
) -> Result<usize> {
    tauri::async_runtime::spawn_blocking(move || install(app, mode, &resolve_profile(&profile)))
        .await
        .map_err(err)?
}

fn install(app: tauri::AppHandle, mode: Mode, profile: &str) -> Result<usize> {
    let state = app.state::<Store>();
    require_model_store_ready(&state)?;
    let preview = plan(&state.models, mode, profile)?;
    if preview.token_needed {
        return Err("请先授权访问说话人分离模型，再保存 Hugging Face 令牌".into());
    }
    if preview
        .free_bytes
        .is_some_and(|free| free < preview.remaining)
    {
        return Err("模型库所在磁盘的可用空间不足".into());
    }
    if preview.items.iter().any(|item| item.state == "damaged") {
        return Err("模型目录有不完整的已安装版本，请检查模型文件或从清单安装其他版本".into());
    }
    let manifests = required(mode, profile)?;
    if let Some((manifest, _)) = manifests
        .iter()
        .zip(&preview.items)
        .find(|(manifest, item)| manifest.id == GATED && item.state == "needed")
    {
        let token = download_token(manifest)?.ok_or("请先保存 Hugging Face 令牌")?;
        let config = manifest
            .files
            .iter()
            .find(|f| f.path == Path::new("config.yaml"))
            .ok_or("说话人分离模型清单缺少配置")?;
        model_transfer::check_gated_access(&Url::parse(&config.url).map_err(err)?, &token)?;
    }
    let jobs = state.model_jobs.lock().map_err(err)?;
    require_model_store_ready(&state)?;
    let plan = plan(&state.models, mode, profile)?;
    if plan.free_bytes.is_some_and(|free| free < plan.remaining) {
        return Err("模型库所在磁盘的可用空间不足".into());
    }
    let mut queued = 0;
    for (manifest, item) in manifests.into_iter().zip(plan.items) {
        if item.state == "needed" && !jobs.contains_key(&manifest.key()) {
            enqueue(&state.models, manifest)?;
            queued += 1;
        }
    }
    drop(jobs);
    if queued > 0 {
        schedule(app)?;
    }
    Ok(queued)
}

#[tauri::command]
pub(crate) async fn enable_model_setup(
    app: tauri::AppHandle,
    mode: Mode,
    profile: String,
) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        require_model_store_ready(&state)?;
        let profile = resolve_profile(&profile);
        let mut ready = Vec::new();
        for manifest in required(mode, &profile)? {
            match inspect(&state.models, manifest)?.state {
                "available" => continue,
                "verified" => {
                    let root = installed_directory(&state.models, &manifest.id, &manifest.version);
                    verify_installed(&root, manifest)?;
                    ready.push(manifest);
                }
                _ => return Err("请先完成所选处理方式的全部下载".into()),
            }
        }
        if ready.is_empty() {
            return Ok(());
        }
        let _gpu = state.gpu.try_lock().map_err(|_| "请等待课堂处理完成")?;
        let _cpu = state.cpu.try_lock().map_err(|_| "请等待课堂处理完成")?;
        let db = state.db.lock().map_err(err)?;
        if db
            .query_row("SELECT EXISTS(SELECT 1 FROM jobs)", [], |row| {
                row.get::<_, bool>(0)
            })
            .map_err(err)?
        {
            return Err("请等队列中的课堂任务完成后再启用模型".into());
        }
        let active = state.models.join(".active");
        directory(&active)?;
        for manifest in ready {
            if !model_available(&state.models, manifest) {
                save_json(
                    &active.join(format!("{}.json", manifest.id)),
                    &json!({"version": manifest.version}),
                )?;
            }
        }
        Ok(())
    })
    .await
    .map_err(err)?
}

fn ollama_config() -> Result<(u16, String)> {
    let port = std::env::var("CLASSROOM_OLLAMA_PORT")
        .unwrap_or_else(|_| "11434".into())
        .parse()
        .map_err(|_| "Ollama 端口配置无效")?;
    let model = std::env::var("CLASSROOM_LLM").unwrap_or_else(|_| "qwen3.5:4b".into());
    Ok((port, model))
}

#[derive(Serialize)]
pub(crate) struct OllamaStatus {
    model: String,
    state: &'static str,
}

#[tauri::command]
pub(crate) async fn local_ollama_status() -> Result<OllamaStatus> {
    tauri::async_runtime::spawn_blocking(|| {
        let (port, model) = ollama_config()?;
        let body = serde_json::to_vec(&json!({"model":model})).map_err(err)?;
        let state = match model_transfer::ollama_model_request(port, false, &body) {
            Ok((200, _)) => "available",
            Ok((404, _)) => "missing",
            Ok(_) => "error",
            Err(_) => "offline",
        };
        Ok(OllamaStatus { model, state })
    })
    .await
    .map_err(err)?
}

#[tauri::command]
pub(crate) async fn pull_local_ollama_model(app: tauri::AppHandle) -> Result<()> {
    static PULL: Mutex<()> = Mutex::new(());
    tauri::async_runtime::spawn_blocking(move || {
        let _pull = PULL.try_lock().map_err(|_| "Ollama 已在下载模型")?;
        let (port, model) = ollama_config()?;
        let body = serde_json::to_vec(&json!({"model":model, "stream":true})).map_err(err)?;
        let (status, response) = model_transfer::ollama_model_request(port, true, &body)
            .map_err(|_| "无法连接本机 Ollama，请打开 Ollama 后再试")?;
        if status != 200 {
            return Err(format!("Ollama 下载请求失败（HTTP {status}）"));
        }
        let mut response = BufReader::new(response);
        let mut line = String::new();
        let mut last_event = None;
        while response
            .by_ref()
            .take(64 * 1024)
            .read_line(&mut line)
            .map_err(err)?
            != 0
        {
            let row: Value =
                serde_json::from_str(&line).map_err(|_| "Ollama 返回了无效的下载状态")?;
            if row.get("error").is_some() {
                return Err("Ollama 下载失败，请检查网络、可用空间和模型名称后重试".into());
            }
            if row["status"] == "success" {
                return Ok(());
            }
            if last_event.is_none_or(|time: std::time::Instant| time.elapsed().as_millis() >= 500) {
                let _ = app.emit(
                    "ollama-model-progress",
                    json!({
                        "total":row["total"].as_u64(), "received":row["completed"].as_u64()
                    }),
                );
                last_event = Some(std::time::Instant::now());
            }
            line.clear();
        }
        Err("Ollama 下载中断，请重试".into())
    })
    .await
    .map_err(err)?
}

fn resolve_profile(profile: &str) -> String {
    if profile.is_empty() {
        crate::jobs::selected_profile()
    } else {
        profile.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_covers_processing_profiles_and_pins_official_files() {
        assert!(required(Mode::Cloud, "qwen").unwrap().is_empty());
        assert_eq!(
            required(Mode::Hybrid, "starter").unwrap()[0].id,
            "faster-whisper-small.en"
        );
        assert_eq!(required(Mode::Local, "whisper").unwrap().len(), 2);
        assert_eq!(required(Mode::Hybrid, "qwen").unwrap().len(), 3);
        for manifest in builtins() {
            manifest.validate().unwrap();
            assert_eq!(manifest.version.len(), 40);
            for file in &manifest.files {
                assert!(file.url.starts_with("https://huggingface.co/"));
                assert!(file
                    .url
                    .contains(&format!("/resolve/{}/", manifest.version)));
            }
        }
    }

    #[test]
    fn plan_reuses_partial_bytes_in_the_selected_model_store() {
        let root = std::env::temp_dir().join(format!("课堂模型 库-{}", uuid::Uuid::new_v4()));
        let manifest = required(Mode::Hybrid, "starter").unwrap()[0];
        assert!(plan(&root, Mode::Cloud, "qwen").unwrap().items.is_empty());
        assert!(!root.exists());
        let initial = plan(&root, Mode::Hybrid, "starter").unwrap().remaining;
        enqueue(&root, manifest).unwrap();
        let job = job_directory(&root, &manifest.id, &manifest.version).unwrap();
        fs::create_dir(job.join("partial")).unwrap();
        let file = job.join("partial").join("model.bin");
        fs::write(&file, [0u8; 100]).unwrap();
        let resumed = plan(&root, Mode::Hybrid, "starter").unwrap();
        assert_eq!(resumed.remaining, initial - 100);
        assert_eq!(resumed.items[0].state, "needed");
        fs::remove_file(file).unwrap();
        fs::remove_dir(job.join("partial")).unwrap();
        fs::remove_file(job.join(MANIFEST)).unwrap();
        fs::remove_file(job.join("status.json")).unwrap();
        fs::remove_dir(job).unwrap();
        fs::remove_dir(root.join(".downloads")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
