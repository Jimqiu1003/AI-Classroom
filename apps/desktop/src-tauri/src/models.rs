use super::{err, model_transfer, Result, Store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, BufReader},
    os::windows::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tauri::{Manager, State};
use url::Url;

const MANIFEST: &str = ".classroom-model.json";
const MODEL_NAMES: &[&str] = &[
    "faster-whisper-small.en",
    "faster-whisper-large-v3",
    "Qwen3-ASR-1.7B",
    "Qwen3-ForcedAligner-0.6B",
    "speaker-diarization-community-1",
];

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    id: String,
    version: String,
    files: Vec<ModelFile>,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct ModelFile {
    path: PathBuf,
    url: String,
    bytes: u64,
    sha256: String,
}

impl Manifest {
    fn validate(&self) -> Result<u64> {
        if !MODEL_NAMES.contains(&self.id.as_str()) || !version_ok(&self.version) {
            return Err("模型名称或版本无效".into());
        }
        if self.files.is_empty() || self.files.len() > 2048 {
            return Err("模型清单文件数无效".into());
        }
        let mut names = BTreeSet::new();
        let mut total = 0u64;
        for file in &self.files {
            let url = Url::parse(&file.url).map_err(err)?;
            if url.scheme() != "https"
                || url.host_str().is_none()
                || url.fragment().is_some()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
            {
                return Err("模型文件必须使用不含凭据的 HTTPS 地址".into());
            }
            if !relative_model_path(&file.path)
                || !names.insert(
                    file.path
                        .to_string_lossy()
                        .replace('\\', "/")
                        .to_ascii_lowercase(),
                )
                || file.bytes == 0
                || file.sha256.len() != 64
                || !file.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err("模型清单包含无效或重复文件".into());
            }
            total = total.checked_add(file.bytes).ok_or("模型总大小溢出")?;
        }
        for name in &names {
            if name
                .split('/')
                .scan(String::new(), |prefix, part| {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(part);
                    Some(prefix.clone())
                })
                .any(|prefix| prefix != *name && names.contains(&prefix))
            {
                return Err("模型清单包含同时用作目录和文件的路径".into());
            }
        }
        Ok(total)
    }

    fn key(&self) -> String {
        format!("{}--{}", self.id, self.version)
    }

    fn load(path: &Path) -> Result<Self> {
        let file = plain_file(path)?;
        if file.metadata().map_err(err)?.len() > 2 * 1024 * 1024 {
            return Err("模型清单过大".into());
        }
        let manifest: Self = serde_json::from_reader(BufReader::new(file)).map_err(err)?;
        manifest.validate()?;
        Ok(manifest)
    }
}

fn version_ok(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 80
        && version.as_bytes()[0].is_ascii_alphanumeric()
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && !version.ends_with('.')
}

fn relative_model_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path.components().all(|part| {
            let Component::Normal(part) = part else {
                return false;
            };
            let Some(part) = part.to_str() else {
                return false;
            };
            let stem = part
                .split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with(['.', ' '])
                && !part
                    .chars()
                    .any(|c| c.is_control() || "<>:\"|?*".contains(c))
                && !matches!(stem.as_str(), "CON" | "AUX" | "PRN" | "NUL")
                && !(stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.as_bytes()[3].is_ascii_digit())
        })
}

fn directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(path).map_err(err),
        Ok(metadata) if metadata.is_dir() && !is_link(&metadata) => Ok(()),
        Ok(_) => Err(format!("模型目录不是普通目录：{}", path.display())),
        Err(error) => Err(err(error)),
    }
}

fn is_link(metadata: &fs::Metadata) -> bool {
    metadata.file_attributes() & 0x400 != 0
}

fn plain_file(path: &Path) -> Result<File> {
    let metadata = fs::symlink_metadata(path).map_err(err)?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err("模型路径不是普通文件".into());
    }
    File::open(path).map_err(err)
}

fn file_path(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut base = root.to_owned();
    for part in relative.parent().ok_or("模型文件路径无效")?.components() {
        base.push(part);
        directory(&base)?;
    }
    let path = base.join(relative.file_name().ok_or("模型文件缺少名称")?);
    if let Ok(metadata) = fs::symlink_metadata(&path) {
        if !metadata.is_file() || is_link(&metadata) {
            return Err("模型文件路径已被占用".into());
        }
    }
    Ok(path)
}

fn save_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().ok_or("配置路径无效")?;
    let temporary = parent.join(format!(".{}.partial", uuid::Uuid::new_v4()));
    let result = (|| {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(err)?;
        serde_json::to_writer_pretty(&file, value).map_err(err)?;
        file.sync_all().map_err(err)?;
        drop(file);
        fs::rename(&temporary, path).map_err(err)
    })();
    let _ = fs::remove_file(temporary);
    result
}

fn job_directory(root: &Path, id: &str, version: &str) -> Result<PathBuf> {
    if !MODEL_NAMES.contains(&id) || !version_ok(version) {
        return Err("模型名称或版本无效".into());
    }
    Ok(root
        .join("models/.downloads")
        .join(format!("{id}--{version}")))
}

fn installed_directory(root: &Path, id: &str, version: &str) -> PathBuf {
    root.join("models/.versions").join(id).join(version)
}

fn enqueue(root: &Path, manifest: &Manifest) -> Result<()> {
    manifest.validate()?;
    directory(&root.join("models"))?;
    directory(&root.join("models/.downloads"))?;
    let job = job_directory(root, &manifest.id, &manifest.version)?;
    directory(&job)?;
    let path = job.join(MANIFEST);
    if path.exists() {
        if Manifest::load(&path)? != *manifest {
            return Err("同一模型版本已有不同的下载清单".into());
        }
    } else {
        save_json(&path, manifest)?;
    }
    if read_status(&job)["state"] == "queued" {
        return Ok(());
    }
    let queued_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(err)?
        .as_nanos() as u64;
    save_json(
        &job.join("status.json"),
        &json!({"state":"queued", "queued_at":queued_at}),
    )
}

fn read_status(job: &Path) -> Value {
    plain_file(&job.join("status.json"))
        .ok()
        .and_then(|file| serde_json::from_reader(BufReader::new(file)).ok())
        .unwrap_or(Value::Null)
}

fn next_download(root: &Path) -> Result<Option<(PathBuf, Manifest)>> {
    let mut next: Option<(u64, PathBuf, Manifest)> = None;
    for entry in fs::read_dir(root.join("models/.downloads")).map_err(err)? {
        let entry = entry.map_err(err)?;
        let job = entry.path();
        let status = read_status(&job);
        if status["state"] != "queued" {
            continue;
        }
        let Ok(manifest) = Manifest::load(&job.join(MANIFEST)) else {
            continue;
        };
        if job != job_directory(root, &manifest.id, &manifest.version)? {
            continue;
        }
        let queued_at = status["queued_at"].as_u64().unwrap_or_default();
        if next
            .as_ref()
            .is_none_or(|(time, path, _)| (queued_at, &job) < (*time, path))
        {
            next = Some((queued_at, job, manifest));
        }
    }
    Ok(next.map(|(_, job, manifest)| (job, manifest)))
}

fn transfer(root: &Path, manifest: &Manifest, pause: &AtomicBool) -> Result<()> {
    let job = job_directory(root, &manifest.id, &manifest.version)?;
    let versions = root.join("models/.versions");
    directory(&versions)?;
    directory(&versions.join(&manifest.id))?;
    let installed = installed_directory(root, &manifest.id, &manifest.version);
    if installed.exists() {
        directory(&installed)?;
        let actual = Manifest::load(&installed.join(MANIFEST))?;
        if actual == *manifest {
            return Ok(());
        }
        return Err("已安装目录属于不同的模型清单".into());
    }
    let contents = job.join("contents");
    let partial = job.join("partial");
    directory(&contents)?;
    directory(&partial)?;
    for file in &manifest.files {
        if pause.load(Ordering::Relaxed) {
            return Err("下载已暂停".into());
        }
        let ready = file_path(&contents, &file.path)?;
        if ready.exists() {
            model_transfer::verify(&ready, file.bytes, &file.sha256)?;
            continue;
        }
        let pending = file_path(&partial, &file.path)?;
        model_transfer::download(
            &Url::parse(&file.url).map_err(err)?,
            &pending,
            file.bytes,
            &file.sha256,
            |_| !pause.load(Ordering::Relaxed),
        )?;
        fs::rename(&pending, &ready).map_err(err)?;
    }
    save_json(&contents.join(MANIFEST), manifest)?;
    fs::rename(contents, installed).map_err(err)
}

fn verify_installed(installed: &Path, manifest: &Manifest) -> Result<()> {
    let files: BTreeMap<_, _> = manifest
        .files
        .iter()
        .map(|file| (file.path.to_string_lossy().replace('\\', "/"), file))
        .collect();
    let required: &[&str] = match manifest.id.as_str() {
        "faster-whisper-small.en" | "faster-whisper-large-v3" => {
            &["config.json", "model.bin", "tokenizer.json"]
        }
        "Qwen3-ASR-1.7B" => &["config.json"],
        "Qwen3-ForcedAligner-0.6B" => &["config.json", "model.safetensors"],
        "speaker-diarization-community-1" => &[
            "config.yaml",
            "segmentation/pytorch_model.bin",
            "embedding/pytorch_model.bin",
            "plda/plda.npz",
            "plda/xvec_transform.npz",
        ],
        _ => return Err("模型类型无法识别".into()),
    };
    let require = |name: &str| {
        let minimum = if name.ends_with(".bin") || name.ends_with(".safetensors") {
            1024
        } else {
            1
        };
        if files.get(name).is_some_and(|file| file.bytes >= minimum) {
            Ok(())
        } else {
            Err(format!("模型缺少正常运行所需的文件：{name}"))
        }
    };
    for name in required {
        require(name)?;
    }
    for file in &manifest.files {
        model_transfer::verify(&installed.join(&file.path), file.bytes, &file.sha256)?;
    }
    if manifest.id == "Qwen3-ASR-1.7B" {
        let filename = "model.safetensors.index.json";
        if let Some(index) = files.get(filename) {
            if index.bytes > 8 * 1024 * 1024 {
                return Err("模型分片索引过大".into());
            }
            let shards: Value =
                serde_json::from_reader(BufReader::new(plain_file(&installed.join(filename))?))
                    .map_err(err)?;
            let weights = shards["weight_map"]
                .as_object()
                .filter(|map| !map.is_empty())
                .ok_or("模型缺少有效的权重分片索引")?;
            for shard in weights.values() {
                let shard = shard
                    .as_str()
                    .filter(|name| !name.contains(['/', '\\']))
                    .ok_or("模型权重分片文件名称无效")?;
                require(shard)?;
            }
        } else {
            require("model.safetensors")?;
        }
    }
    Ok(())
}

#[tauri::command]
pub(super) async fn inspect_model_manifest() -> Result<Option<Value>> {
    let Some(file) = rfd::AsyncFileDialog::new()
        .add_filter("模型清单", &["json"])
        .pick_file()
        .await
    else {
        return Ok(None);
    };
    let manifest = Manifest::load(file.path())?;
    let bytes = manifest.validate()?;
    Ok(Some(json!({"manifest":manifest, "bytes":bytes})))
}

#[tauri::command]
pub(super) fn download_model(app: tauri::AppHandle, definition: Value) -> Result<()> {
    let manifest: Manifest = serde_json::from_value(definition).map_err(err)?;
    launch(app, manifest)
}

fn launch(app: tauri::AppHandle, manifest: Manifest) -> Result<()> {
    let state = app.state::<Store>();
    let active = state.model_jobs.lock().map_err(err)?;
    if !active.contains_key(&manifest.key()) {
        enqueue(&state.root, &manifest)?;
    }
    drop(active);
    schedule(app)
}

fn schedule(app: tauri::AppHandle) -> Result<()> {
    let state = app.state::<Store>();
    let mut active = state.model_jobs.lock().map_err(err)?;
    if !active.is_empty() {
        return Ok(());
    }
    let Some((job, manifest)) = next_download(&state.root)? else {
        return Ok(());
    };
    save_json(&job.join("status.json"), &json!({"state":"running"}))?;
    let key = manifest.key();
    let pause = Arc::new(AtomicBool::new(false));
    active.insert(key.clone(), pause.clone());
    drop(active);
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        let outcome = transfer(&state.root, &manifest, &pause);
        let status = match outcome {
            Ok(()) => json!({"state":"verified"}),
            Err(_) if pause.load(Ordering::Relaxed) => json!({"state":"paused"}),
            Err(error) => json!({"state":"failed", "detail":error}),
        };
        if let Err(error) = save_json(&job.join("status.json"), &status) {
            eprintln!("Could not persist model download status: {error}");
        }
        if let Ok(mut active) = state.model_jobs.lock() {
            active.remove(&key);
        }
        if let Err(error) = schedule(app) {
            eprintln!("Could not start the next model download: {error}");
        }
    });
    Ok(())
}

#[tauri::command]
pub(super) fn pause_model_download(state: State<Store>, id: String, version: String) -> Result<()> {
    let job = job_directory(&state.root, &id, &version)?;
    let key = format!("{id}--{version}");
    let active = state.model_jobs.lock().map_err(err)?;
    if let Some(pause) = active.get(&key) {
        pause.store(true, Ordering::Relaxed);
        return Ok(());
    }
    if read_status(&job)["state"] == "queued" {
        return save_json(&job.join("status.json"), &json!({"state":"paused"}));
    }
    Err("该模型没有正在下载或排队".into())
}

#[tauri::command]
pub(super) fn resume_model_download(
    app: tauri::AppHandle,
    id: String,
    version: String,
) -> Result<()> {
    let state = app.state::<Store>();
    let path = job_directory(&state.root, &id, &version)?.join(MANIFEST);
    let manifest = Manifest::load(&path)?;
    if manifest.id != id || manifest.version != version {
        return Err("已保存的下载清单与任务不符".into());
    }
    launch(app, manifest)
}

#[tauri::command]
pub(super) async fn activate_model(
    app: tauri::AppHandle,
    id: String,
    version: String,
) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        if !MODEL_NAMES.contains(&id.as_str()) || !version_ok(&version) {
            return Err("模型名称或版本无效".into());
        }
        let installed = installed_directory(&state.root, &id, &version);
        let manifest = Manifest::load(&installed.join(MANIFEST))?;
        if manifest.id != id || manifest.version != version {
            return Err("安装清单与请求不符".into());
        }
        verify_installed(&installed, &manifest)?;
        let _gpu = state
            .gpu
            .try_lock()
            .map_err(|_| "请等待处理完成后再切换模型")?;
        let _cpu = state
            .cpu
            .try_lock()
            .map_err(|_| "请等待处理完成后再切换模型")?;
        let db = state.db.lock().map_err(err)?;
        if db
            .query_row("SELECT EXISTS(SELECT 1 FROM jobs)", [], |row| {
                row.get::<_, bool>(0)
            })
            .map_err(err)?
        {
            return Err("请等队列中的任务完成后再切换模型".into());
        }
        let active = state.root.join("models/.active");
        directory(&active)?;
        save_json(
            &active.join(format!("{id}.json")),
            &json!({"version":version}),
        )
    })
    .await
    .map_err(err)?
}

#[tauri::command]
pub(super) fn model_jobs(state: State<Store>) -> Result<Vec<Value>> {
    let jobs = state.root.join("models/.downloads");
    let entries = match fs::read_dir(jobs) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(err(error)),
    };
    let active = state.model_jobs.lock().map_err(err)?;
    let mut result = BTreeMap::new();
    for entry in entries.flatten() {
        let job = entry.path();
        let Ok(manifest) = Manifest::load(&job.join(MANIFEST)) else {
            continue;
        };
        if job != job_directory(&state.root, &manifest.id, &manifest.version)? {
            continue;
        }
        let status = read_status(&job);
        let installed = installed_directory(&state.root, &manifest.id, &manifest.version)
            .join(MANIFEST)
            .is_file();
        let running = active.contains_key(&manifest.key());
        let selected: Value = File::open(
            state
                .root
                .join("models/.active")
                .join(format!("{}.json", manifest.id)),
        )
        .ok()
        .and_then(|file| serde_json::from_reader(BufReader::new(file)).ok())
        .unwrap_or(Value::Null);
        let mut received = 0u64;
        for file in &manifest.files {
            let size = ["contents", "partial"]
                .iter()
                .find_map(|part| {
                    fs::metadata(job.join(part).join(&file.path))
                        .ok()
                        .map(|meta| meta.len())
                })
                .unwrap_or(0);
            received += if installed {
                file.bytes
            } else {
                size.min(file.bytes)
            };
        }
        let label = if installed {
            "verified"
        } else if running {
            "running"
        } else {
            match status["state"].as_str() {
                Some("failed") => "failed",
                Some("queued") if !active.is_empty() => "queued",
                _ => "paused",
            }
        };
        result.insert(
            manifest.key(),
            json!({
                "id":manifest.id, "version":manifest.version, "received":received,
                "total":manifest.validate()?, "state":label, "detail":status["detail"],
                "selected":selected["version"] == manifest.version
            }),
        );
    }
    Ok(result.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn manifest(version: &str, contents: &[u8]) -> Manifest {
        Manifest {
            id: MODEL_NAMES[0].to_owned(),
            version: version.to_owned(),
            files: vec![ModelFile {
                path: "model.bin".into(),
                url: "https://example.invalid/model.bin".to_owned(),
                bytes: contents.len() as u64,
                sha256: format!("{:x}", Sha256::digest(contents)),
            }],
        }
    }

    #[test]
    fn queue_and_verified_publication_preserve_prior_version() {
        let root =
            std::env::temp_dir().join(format!("classroom-model-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let first = manifest("1.0", b"first model");
        let second = manifest("2.0", b"next model");
        enqueue(&root, &first).unwrap();
        enqueue(&root, &second).unwrap();
        let (first_job, next) = next_download(&root).unwrap().unwrap();
        assert_eq!(next.version, first.version);
        save_json(&first_job.join("status.json"), &json!({"state":"running"})).unwrap();
        assert_eq!(
            next_download(&root).unwrap().unwrap().1.version,
            second.version
        );
        for (definition, contents) in [(&first, &b"first model"[..]), (&second, &b"next model"[..])]
        {
            let job = job_directory(&root, &definition.id, &definition.version).unwrap();
            let partial = job.join("partial");
            fs::create_dir(&partial).unwrap();
            fs::write(partial.join("model.bin"), contents).unwrap();
            transfer(&root, definition, &AtomicBool::new(false)).unwrap();
        }
        for (definition, contents) in [(&first, &b"first model"[..]), (&second, &b"next model"[..])]
        {
            let installed = installed_directory(&root, &definition.id, &definition.version);
            assert_eq!(fs::read(installed.join("model.bin")).unwrap(), contents);
            assert!(Manifest::load(&installed.join(MANIFEST)).unwrap() == *definition);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn manifest_rejects_unsafe_destinations_and_credentials() {
        let mut definition = manifest("1.0", b"data");
        definition.files[0].path = "weights/../user.db".into();
        assert!(definition.validate().is_err());
        definition.files[0].path = "NUL.bin".into();
        assert!(definition.validate().is_err());
        definition.files[0].path = "weights.bin".into();
        definition.files[0].url = "https://user:password@example.invalid/weights".into();
        assert!(definition.validate().is_err());
    }

    #[test]
    fn an_incomplete_model_cannot_be_activated_even_when_its_file_hash_is_valid() {
        let definition = manifest("1.0", b"valid hash for part of the model");
        assert!(verify_installed(Path::new("."), &definition)
            .unwrap_err()
            .contains("config.json"));
    }
}
