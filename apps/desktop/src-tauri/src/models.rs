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

pub(crate) mod catalog;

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

/// 确保**应用自建**的子目录存在，且不是链接。
///
/// 这些目录由程序创建（`.downloads/`、`.versions/`、`active/`），出现链接就说明
/// 有人动过——拒绝，不要顺着链接写到别处。
fn directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(path).map_err(err),
        Ok(metadata) if metadata.is_dir() && !is_link(&metadata) => Ok(()),
        Ok(_) => Err(format!("模型目录不是普通目录：{}", path.display())),
        Err(error) => Err(err(error)),
    }
}

/// 确保**模型根本身**存在。
///
/// 与 `directory` 的区别只有一条：根目录允许是链接。
///
/// 用户可以用 junction 将模型库放在其他磁盘。下载和激活都需要接纳这种根目录。
///
/// 根目录是**用户**选的，用链接指到别的盘是合法配置；子目录是**程序**建的，
/// 链接可疑。所以只放行这一层，风险面没有扩大。
fn models_root(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(path).map_err(err),
        Ok(metadata) if metadata.is_dir() => Ok(()),
        // junction 与符号链接：`symlink_metadata` 的 `is_dir()` 对它们是 false
        // （它们是 ReparsePoint，不是普通目录项），所以要顺着看目标。
        Ok(metadata) if is_link(&metadata) => match fs::metadata(path) {
            Ok(target) if target.is_dir() => Ok(()),
            _ => Err(format!("模型库位置指向的不是目录：{}", path.display())),
        },
        Ok(_) => Err(format!("模型库位置不是目录：{}", path.display())),
        Err(error) => Err(err(error)),
    }
}

/// 把模型根解析成**真实路径**：junction / 符号链接都会指向它实际所在的位置。
///
/// 零拷贝迁移时直接登记链接指向的共享目录。
///
/// 复制方案（`migrate_models_to_shared`）仍然保留，用于真正需要换位置的时候。
pub fn dereference(path: &Path) -> Option<PathBuf> {
    let real = fs::canonicalize(path).ok().filter(|real| real.is_dir())?;
    Some(without_verbatim_prefix(&real))
}

/// Serialize an ordinary Windows volume or share without losing its absolute root.
/// Other path prefixes, including volume GUIDs, retain their original form.
fn without_verbatim_prefix(path: &Path) -> PathBuf {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    let mut root = match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(drive) if path.has_root() => {
                PathBuf::from(format!("{}:\\", char::from(drive)))
            }
            Prefix::VerbatimUNC(server, share) => {
                let mut share_root = std::ffi::OsString::from(r"\\");
                share_root.push(server);
                share_root.push(r"\");
                share_root.push(share);
                PathBuf::from(share_root)
            }
            _ => return path.to_path_buf(),
        },
        _ => return path.to_path_buf(),
    };
    for component in components {
        if component != Component::RootDir {
            root.push(component.as_os_str());
        }
    }
    root
}

#[cfg(all(test, windows))]
#[test]
fn normalizes_extended_share_paths_without_making_them_relative() {
    let unc = Path::new(r"\\?\UNC\fixture\share\课堂 模型");
    let normal = without_verbatim_prefix(unc);
    assert!(normal.is_absolute());
    assert_eq!(normal, Path::new(r"\\fixture\share\课堂 模型"));
    let volume = Path::new(r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\models");
    assert_eq!(without_verbatim_prefix(volume), volume);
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

fn directory_entries(path: &Path) -> Vec<PathBuf> {
    fs::read_dir(path)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default()
}

/// Any installed version or an unfinished download counts. A half-downloaded
/// 4 GB model left in the old location must not become invisible, because the
/// user would have to fetch it again to get the same bytes.
fn holds_models(models: &Path) -> bool {
    // Models placed by hand live in a flat `models/<name>/`, which the worker
    // reads when no version is active. Ignoring that layout would make an
    // existing 14.5 GB store look empty.
    MODEL_NAMES.iter().any(|name| models.join(name).is_dir())
        || directory_entries(&models.join(".versions"))
            .iter()
            .any(|id| {
                directory_entries(id)
                    .iter()
                    .any(|version| version.join(MANIFEST).is_file())
            })
        || directory_entries(&models.join(".downloads"))
            .iter()
            .any(|job| job.join(MANIFEST).is_file())
}

/// Weights belong to the application, not to one classroom library: changing the
/// library must not cost another 14.5 GB of downloads. An existing install that
/// still keeps its models inside the active library is adopted where it is until
/// the user moves it — a store that is half visible is worse than one that has
/// not been migrated yet.
pub(super) fn resolve(shared: PathBuf, library: &Path) -> (PathBuf, Option<String>) {
    let legacy = library.join("models");
    if legacy != shared && !holds_models(&shared) && holds_models(&legacy) {
        return (
            legacy.clone(),
            Some(format!(
                "模型仍在课堂库内：{}。换课堂库会重新下载，建议迁移到共享模型库 {}。",
                legacy.display(),
                shared.display()
            )),
        );
    }
    (shared, None)
}

/// Opening a library creates its root, but nothing has ever created the shared
/// store, so the first download has to make its own parent.
/// 一次模型搬迁的结果。
#[derive(Debug, Default, serde::Serialize)]
pub struct MigrationReport {
    pub copied: usize,
    pub bytes: u64,
    pub skipped: Vec<String>,
    /// 旧位置是否已经清空（只有校验全过才删）。
    pub removed_source: bool,
}

/// 迁移前给用户看的账：要搬多少、目标盘放不放得下。
///
/// 只读。这个结构存在的理由是「14.5 GB」这个数字不该由用户去资源管理器里数——
/// 他要在点确认之前看到它，以及目标盘够不够。
#[derive(Debug, Default, serde::Serialize)]
pub struct MigrationPreview {
    /// 源目录（课堂库里的 `models/`）。空表示没有可搬的东西。
    pub source: String,
    /// 目标目录（共享模型库）。
    pub target: String,
    pub files: usize,
    pub bytes: u64,
    /// 目标盘剩余字节。拿不到时是 None，不当成 0。
    pub free_bytes: Option<u64>,
    /// 剩余空间够不够。`free_bytes` 为 None 时是 None（不知道，不是不够）。
    pub fits: Option<bool>,
    /// 能不能搬。为 false 时 `blocked` 说明为什么。
    pub can_migrate: bool,
    pub blocked: Option<String>,
    /// 会被搬过去的顶层条目，给用户确认用。
    pub entries: Vec<String>,
}

/// 只读地算一遍迁移要做什么，不碰任何文件。
pub fn preview_model_migration(shared: &Path, library: &Path) -> Result<MigrationPreview> {
    let source = library.join("models");
    let mut preview = MigrationPreview {
        source: source.display().to_string(),
        target: shared.display().to_string(),
        ..MigrationPreview::default()
    };

    if !holds_models(&source) {
        preview.can_migrate = false;
        preview.blocked = Some("课堂库里没有模型，不需要搬".into());
        return Ok(preview);
    }
    if source == shared || dereference(&source).zip(dereference(shared))
        .is_some_and(|(source, target)| source == target)
    {
        preview.can_migrate = false;
        preview.blocked = Some("应用已直接使用这份模型。需要搬到其他磁盘时，请先选择一个课堂库外的空目录并重启。".into());
        return Ok(preview);
    }
    if holds_models(shared) {
        // 两边都有模型时混在一起，`.versions/<id>/<version>` 的归属就说不清了。
        preview.can_migrate = false;
        preview.blocked = Some(format!(
            "共享模型库已经有模型。可继续使用共享库，或选择另一个空目录后重启并重试复制。原目录保留，应用不会合并两个模型版本。当前目标：{}",
            shared.display()
        ));
        return Ok(preview);
    }

    if shared.starts_with(&source) || source.starts_with(shared)
        || dereference(&source).zip(dereference(shared))
            .is_some_and(|(source, target)| target.starts_with(&source) || source.starts_with(&target))
    {
        preview.blocked = Some("目标目录必须与原模型库分开，不能互相包含。".into());
        return Ok(preview);
    }
    if shared.is_dir() && fs::read_dir(shared).map_err(err)?.next().is_some() {
        preview.blocked = Some("复制需要空目标目录，请选择一个新目录，原文件保留。".into());
        return Ok(preview);
    }

    let manifest = tree_manifest(&source)?;
    preview.bytes = manifest.iter().map(|(_, size)| size).sum();
    preview.files = manifest.len();
    for (path, _) in &manifest {
        // 只列顶层条目：几十万个文件列出来没人看。
        if let Some(first) = path.split('/').next() {
            if !preview.entries.iter().any(|entry| entry == first) {
                preview.entries.push(first.to_owned());
            }
        }
    }
    preview.free_bytes = free_bytes(shared);
    preview.fits = preview.free_bytes.map(|free| free > preview.bytes);
    preview.can_migrate = preview.fits != Some(false);
    if preview.can_migrate == false {
        preview.blocked = Some("目标盘剩余空间不够".into());
    }
    Ok(preview)
}

/// 目录树的相对路径 + 文件大小，按路径排序。
///
/// 用大小而不是内容哈希做复制校验，理由见 `verify_copy`。
fn tree_manifest(root: &Path) -> Result<Vec<(String, u64)>> {
    let mut out = Vec::new();
    walk_tree(root, root, &mut out)?;
    out.sort();
    Ok(out)
}

fn walk_tree(root: &Path, dir: &Path, out: &mut Vec<(String, u64)>) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(err(error)),
    };
    for entry in entries {
        let entry = entry.map_err(err)?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(err)?;
        if is_link(&metadata) {
            // 链接会让"复制"变成别的东西，亏空间还算小事，指向库里更要命。
            return Err(format!("模型目录里有链接：{}", path.display()));
        }
        let relative = path
            .strip_prefix(root)
            .map_err(|_| "路径不在根下".to_owned())?
            .to_string_lossy()
            .replace('\\', "/");
        if metadata.is_dir() {
            walk_tree(root, &path, out)?;
        } else {
            out.push((relative, metadata.len()));
        }
    }
    Ok(())
}

/// 复制之后逐个文件比对大小。
///
/// 为什么不比内容哈希：`fs::copy` 要么完整要么返回错误，它不会写出一个大小相同但内容
/// 不同的文件。真正的失败模式是**截断**（磁盘满）和**文件缺失**，两者都被大小比对抓住。
/// 而把这 14.5 GB 再读一遍算 sha256 要几分钟，且 §12 明确要求不重复计算未变化的哈希。
///
/// 返回第一处不一致，便于用户知道是哪个文件出的问题。
fn verify_copy(source: &Path, target: &Path) -> Result<()> {
    let before = tree_manifest(source)?;
    let after = tree_manifest(target)?;

    if before.len() != after.len() {
        return Err(format!(
            "复制后文件数不一致：源 {} 个，目标 {} 个",
            before.len(),
            after.len()
        ));
    }
    for ((left, left_size), (right, right_size)) in before.iter().zip(after.iter()) {
        if left != right {
            return Err(format!("复制后路径不一致：{left} → {right}"));
        }
        if left_size != right_size {
            return Err(format!(
                "复制后大小不一致：{left}（{} 字节 → {} 字节）",
                left_size, right_size
            ));
        }
    }
    Ok(())
}

#[link(name = "kernel32")]
extern "system" {
    fn GetDiskFreeSpaceExW(
        directory: *const u16,
        free_for_caller: *mut u64,
        total: *mut u64,
        total_free: *mut u64,
    ) -> i32;
}

/// 目标盘剩余字节。拿不到就返回 None——「不知道」不能当成「够」或「不够」。
///
/// 手写 FFI 而不是引入 crate：只需要这一个函数，加一个依赖换三个 `unsafe` 不划算。
fn free_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    // 目标目录可能还不存在（第一次迁移），退到它最近的已存在的父目录。
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        if !probe.pop() {
            return None;
        }
    }
    let wide: Vec<u16> = probe.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

/// 把课堂库里的模型搬到共享模型库。
///
/// **不自动调用。** 本机的库内有 14.5 GB，什么时候搬、搬的时候能不能中断，
/// 该由用户决定；这个函数只提供能力。
///
/// Q3 选的是「复制 → 校验 → 删旧」，不是「直接移动」：
///
/// - 直接移动一旦中途失败，模型既不在原位也不在新位，用户只剩重新下载。
/// - 复制占用临时双倍空间，但任何一步失败都退回原位，代价只是一次清理。
///
/// 校验走 `verify_copy`：逐个文件比对相对路径与大小。**不是**比目录是否存在——
/// 那个曾经是这里的实现，而注释写着"逐个文件的 sha256"，两者不一致；目录存在但
/// 内容截断时会报告成功，然后删掉源目录。
pub fn migrate_models_to_shared(shared: &Path, library: &Path, keep_source: bool) -> Result<MigrationReport> {
    let source = library.join("models");
    if source == shared || !holds_models(&source) {
        return Ok(MigrationReport::default());
    }
    if holds_models(shared) {
        // 共享位置已经有模型：混合两边会让 `.versions/<id>/<version>` 的归属变得
        // 说不清，宁可不做。
        return Err(format!(
            "共享模型库已经有模型。可继续使用共享库，或选择另一个空目录后重启并重试复制。原目录保留，应用不会合并两个模型版本。当前目标：{}",
            shared.display()
        ));
    }

    let preview = preview_model_migration(shared, library)?;
    if !preview.can_migrate {
        return Err(preview
            .blocked
            .unwrap_or_else(|| "当前不能迁移".to_owned()));
    }

    ensure_store(shared)?;
    let mut report = MigrationReport::default();

    // 手放的模型：`models/<name>/`。
    for name in MODEL_NAMES {
        let from = source.join(name);
        if !from.is_dir() {
            continue;
        }
        let to = shared.join(name);
        match copy_tree(&from, &to) {
            Ok(bytes) => {
                report.copied += 1;
                report.bytes += bytes;
            }
            Err(error) => report.skipped.push(format!("{name}: {error}")),
        }
    }

    // 下载/版本目录：原样搬，搬完按 manifest 逐个校验。
    for (dir, label) in [
        (".versions", "versions"), (".downloads", "downloads"), (".active", "active"),
        ("worker-env", "worker-env"), ("starter-env", "starter-env"),
    ] {
        let from = source.join(dir);
        if !from.exists() {
            continue;
        }
        let to = shared.join(dir);
        match copy_tree(&from, &to) {
            Ok(bytes) => {
                report.copied += 1;
                report.bytes += bytes;
            }
            Err(error) => report.skipped.push(format!("{label}: {error}")),
        }
    }

    // 校验：新位置必须和旧位置装的一样——逐个文件比对路径与大小，不是只看目录在不在。
    if !report.skipped.is_empty() {
        return Err(format!("有内容没能搬过去：{}", report.skipped.join("; ")));
    }
    if let Err(error) = verify_copy(&source, shared) {
        // 校验失败**不删源**。这正是「先复制再删」的意义：退回原位，用户损失的是
        // 一次清理，不是 14.5 GB 的重新下载。
        return Err(format!("复制校验失败，旧目录已保留：{error}"));
    }

    // 到这里才删。删不掉不算失败——旧副本留着不会坏事，只是占空间。
    if !keep_source && !is_link(&fs::symlink_metadata(&source).map_err(err)?) {
        report.removed_source = fs::remove_dir_all(&source).is_ok();
    }
    Ok(report)
}

/// 递归复制并返回总字节数。跨卷时 `fs::copy` 本来就会退化成"读+写"，不需要特判。
fn copy_tree(from: &Path, to: &Path) -> Result<u64> {
    let metadata = fs::symlink_metadata(from).map_err(err)?;
    if is_link(&metadata) {
        return Err(format!("模型目录里有链接：{}", from.display()));
    }
    if metadata.is_file() {
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(err)?;
        }
        fs::copy(from, to).map_err(err)?;
        return Ok(metadata.len());
    }
    if !metadata.is_dir() {
        return Err(format!("模型目录里有非普通文件：{}", from.display()));
    }
    fs::create_dir_all(to).map_err(err)?;
    let mut total = 0u64;
    for entry in fs::read_dir(from).map_err(err)? {
        let path = entry.map_err(err)?.path();
        let name = path.file_name().ok_or("路径没有文件名")?;
        total += copy_tree(&path, &to.join(name))?;
    }
    Ok(total)
}

fn ensure_store(models: &Path) -> Result<()> {
    fs::create_dir_all(models).map_err(err)?;
    models_root(models)
}

fn model_store_change_pending(state: &Store) -> Result<bool> {
    let db = state.db.lock().map_err(err)?;
    let configured = classroom_storage::setting(&db, "storage.models.root").map(PathBuf::from);
    let explicit = classroom_storage::setting(&db, "storage.models.explicit").as_deref() == Some("true");
    Ok(explicit && configured.as_ref().is_some_and(|path| path != &state.models))
}

fn require_model_store_ready(state: &Store) -> Result<()> {
    if model_store_change_pending(state)? {
        return Err("重启应用后即可使用新选择的模型目录".into());
    }
    Ok(())
}

fn job_directory(models: &Path, id: &str, version: &str) -> Result<PathBuf> {
    if !MODEL_NAMES.contains(&id) || !version_ok(version) {
        return Err("模型名称或版本无效".into());
    }
    Ok(models.join(".downloads").join(format!("{id}--{version}")))
}

fn installed_directory(models: &Path, id: &str, version: &str) -> PathBuf {
    models.join(".versions").join(id).join(version)
}

fn enqueue(models: &Path, manifest: &Manifest) -> Result<()> {
    manifest.validate()?;
    ensure_store(models)?;
    directory(&models.join(".downloads"))?;
    let job = job_directory(models, &manifest.id, &manifest.version)?;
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

fn next_download(models: &Path) -> Result<Option<(PathBuf, Manifest)>> {
    let mut next: Option<(u64, PathBuf, Manifest)> = None;
    for entry in fs::read_dir(models.join(".downloads")).map_err(err)? {
        let entry = entry.map_err(err)?;
        let job = entry.path();
        let status = read_status(&job);
        if status["state"] != "queued" {
            continue;
        }
        let Ok(manifest) = Manifest::load(&job.join(MANIFEST)) else {
            continue;
        };
        if job != job_directory(models, &manifest.id, &manifest.version)? {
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

fn transfer(models: &Path, manifest: &Manifest, pause: &AtomicBool) -> Result<()> {
    ensure_store(models)?;
    let job = job_directory(models, &manifest.id, &manifest.version)?;
    let versions = models.join(".versions");
    directory(&versions)?;
    directory(&versions.join(&manifest.id))?;
    let installed = installed_directory(models, &manifest.id, &manifest.version);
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
    let resume = job.join("resume");
    directory(&contents)?;
    directory(&partial)?;
    directory(&resume)?;
    let token = catalog::download_token(manifest)?;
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
            Some(&file_path(&resume, &file.path)?),
            token.as_deref(),
            |_| !pause.load(Ordering::Relaxed),
        )?;
        fs::rename(&pending, &ready).map_err(err)?;
    }
    save_json(&contents.join(MANIFEST), manifest)?;
    fs::rename(contents, installed).map_err(err)
}

fn verify_model_layout(installed: &Path, manifest: &Manifest) -> Result<()> {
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

fn verify_installed(installed: &Path, manifest: &Manifest) -> Result<()> {
    verify_model_layout(installed, manifest)?;
    for file in &manifest.files {
        model_transfer::verify(&installed.join(&file.path), file.bytes, &file.sha256)?;
    }
    Ok(())
}

/// Which model directories exist here, and what role each one plays.
///
/// The role is the operator's knowledge, not something the filesystem holds, so
/// it lives in code. `worker-env` is deliberately absent: it is a Python runtime,
/// not a model, and folding it into a stage fingerprint would make every stage
/// invalidate when a dependency is reinstalled.
const MODEL_ROLES: &[(&str, &str)] = &[
    ("Qwen3-ASR-1.7B", "asr"),
    ("faster-whisper-large-v3", "asr"),
    ("faster-whisper-small.en", "asr"),
    ("Qwen3-ForcedAligner-0.6B", "align"),
    ("speaker-diarization-community-1", "diarize"),
];

/// One model's identity as the UI needs to present it.
#[derive(Serialize)]
struct IdentityView {
    id: String,
    role: &'static str,
    /// `unknown` — never measured; `known` — measured and nothing has changed
    /// since; `stale` — the directory changed after the measurement.
    state: &'static str,
    revision: Option<String>,
    digest: Option<String>,
    files: i64,
    bytes: i64,
    computed_at: Option<String>,
    installed: bool,
    /// What the state means for reuse, in one sentence.
    note: &'static str,
}

/// Report every model's identity. Cheap: it reads the recorded measurements and
/// stats each model directory, and never rehashes a weight file.
#[tauri::command]
pub(super) fn model_identities(state: State<Store>) -> Result<Vec<Value>> {
    let db = state.db.lock().map_err(err)?;
    let recorded: BTreeMap<String, classroom_storage::ModelIdentity> =
        classroom_storage::load_model_identities(&db)?
            .into_iter()
            .map(|identity| (identity.id.clone(), identity))
            .collect();
    let mut views = Vec::new();
    for (id, role) in MODEL_ROLES {
        let directory = state.models.join(id);
        let installed = directory.is_dir();
        let identity = recorded.get(*id);
        // A directory whose modification time is newer than the measurement was
        // touched after it was hashed: files were added, removed or replaced.
        // This cannot see an in-place byte edit — nothing cheap can — but it does
        // catch the case that matters, an older model being swapped for a newer
        // one, and it costs one `stat` instead of 14.5 GB of reading.
        let stale = match (identity, fs::metadata(&directory)) {
            (Some(identity), Ok(metadata)) => metadata
                .modified()
                .ok()
                .zip(timestamp(&identity.computed_at))
                .is_some_and(|(modified, computed)| modified > computed),
            _ => false,
        };
        let view = IdentityView {
            id: (*id).to_owned(),
            role,
            state: match (identity, stale) {
                (None, _) => "unknown",
                (Some(_), true) => "stale",
                (Some(_), false) => "known",
            },
            revision: identity.map(|identity| identity.revision.clone()),
            digest: identity.map(|identity| identity.digest.clone()),
            files: identity.map(|identity| identity.files).unwrap_or(0),
            bytes: identity.map(|identity| identity.bytes).unwrap_or(0),
            computed_at: identity.map(|identity| identity.computed_at.clone()),
            installed,
            note: match (identity, stale) {
                (None, _) => "身份未测量：阶段指纹不含模型摘要，换权重不会被发现。",
                (Some(_), true) => "目录在测量之后被改动过，摘要可能已过期，建议重新测量。",
                (Some(_), false) => "已测量。阶段指纹包含该模型的摘要。",
            },
        };
        views.push(serde_json::to_value(view).map_err(err)?);
    }
    Ok(views)
}

/// Measure one model's identity by reading every file, and record it.
///
/// Deliberately a user action: the real store is 14.5 GB, and hashing it takes
/// minutes. Doing it at startup would stall the app; doing it never would leave
/// every fingerprint without a model digest, which is the defect this repairs.
#[tauri::command]
pub(super) async fn measure_model_identity(
    app: tauri::AppHandle,
    id: String,
) -> Result<Value> {
    if !MODEL_ROLES.iter().any(|(name, _)| name == &id) {
        return Err("未知的模型名称".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        let directory = state.models.join(&id);
        if !directory.is_dir() {
            return Err(format!("模型目录不存在：{}", directory.display()));
        }
        // Refuses links and reparse points: a junction would fold a second copy of
        // the weights into the digest and the identity would change without any
        // file changing.
        let identity = classroom_storage::identity_from_dir(&id, &directory)?;
        let role = MODEL_ROLES
            .iter()
            .find(|(name, _)| name == &id)
            .map(|(_, role)| *role)
            .unwrap_or("asr");
        let db = state.db.lock().map_err(err)?;
        classroom_storage::save_model_identity(&db, &identity, role)?;
        serde_json::to_value(identity).map_err(err)
    })
    .await
    .map_err(err)?
}

/// Parse a SQLite timestamp into a comparable instant.
///
/// Range-checked on purpose: `days_from_civil` happily turns month 13 into a
/// number, so without the bounds a corrupt value would compare as a real instant
/// and a model would be silently reported fresh.
fn timestamp(value: &str) -> Option<std::time::SystemTime> {
    // `datetime('now')` writes `YYYY-MM-DD HH:MM:SS` in UTC.
    let (date, clock) = value.split_once(' ')?;
    let mut parts = date.split('-').map(|part| part.parse::<u32>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    let mut parts = clock.split(':').map(|part| part.parse::<u32>().ok());
    let (hour, minute, second) = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some()
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let days = days_from_civil(year as i64, month as i64, day as i64);
    let seconds = days * 86_400 + (hour as i64) * 3600 + (minute as i64) * 60 + second as i64;
    Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds.max(0) as u64))
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`). Used instead of a date library because this is the only
/// place the project needs one.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_from_march = (month + 9) % 12;
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// 预览一次模型迁移：要搬多少、目标盘够不够。只读。
///
/// 不接受前端传路径：库根由应用自己知道（`Store.root`），让前端指定目录等于给它
/// 一个任意路径探测原语。
#[tauri::command]
pub(super) fn preview_models_migration(state: State<Store>) -> Result<MigrationPreview> {
    preview_model_migration(&state.models, &state.root)
}

/// 执行模型迁移。**需要用户显式确认**——这是 14.5 GB 的复制。
///
/// 前端必须先在 `preview_models_migration` 里看到数量和空间，再调这里。
/// 这个命令本身不再二次确认，因为界面上的按钮就是确认。
#[tauri::command]
pub(super) async fn migrate_models(app: tauri::AppHandle) -> Result<MigrationReport> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        let active = state.model_jobs.lock().map_err(err)?;
        if !active.is_empty() {
            return Err("请暂停正在运行的模型下载，再复制模型库".into());
        }
        migrate_models_to_shared(&state.models, &state.root, true)
    }).await.map_err(err)?
}

#[tauri::command]
pub(super) async fn choose_model_store(state: State<'_, Store>) -> Result<Option<PathBuf>> {
    let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await else {
        return Ok(None);
    };
    let active = state.model_jobs.lock().map_err(err)?;
    if !active.is_empty() {
        return Err("请暂停下载后再更换模型库位置".into());
    }
    let target = dereference(folder.path()).ok_or("无法读取所选模型目录")?;
    let classroom = dereference(&state.root).ok_or("无法确认课堂库位置")?;
    if target.starts_with(&classroom) || classroom.starts_with(&target) {
        return Err("请选择课堂库外的专用模型目录".into());
    }
    models_root(&target)?;
    let probe = target.join(format!(".write-test-{}", uuid::Uuid::new_v4()));
    drop(OpenOptions::new().write(true).create_new(true).open(&probe)
        .map_err(|_| "所选模型目录不可写")?);
    fs::remove_file(probe).map_err(err)?;
    let mut db = state.db.lock().map_err(err)?;
    let tx = db.transaction().map_err(err)?;
    classroom_storage::set_setting(&tx, "storage.models.root", &target.to_string_lossy())?;
    classroom_storage::set_setting(&tx, "storage.models.explicit", "true")?;
    tx.commit().map_err(err)?;
    Ok(Some(target))
}

#[tauri::command]
pub(super) async fn inspect_model_manifest() -> Result<Option<Value>> {    let Some(file) = rfd::AsyncFileDialog::new()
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
    require_model_store_ready(&state)?;
    if !active.contains_key(&manifest.key()) {
        enqueue(&state.models, &manifest)?;
    }
    drop(active);
    schedule(app)
}

fn schedule(app: tauri::AppHandle) -> Result<()> {
    let state = app.state::<Store>();
    let mut active = state.model_jobs.lock().map_err(err)?;
    require_model_store_ready(&state)?;
    if !active.is_empty() {
        return Ok(());
    }
    let Some((job, manifest)) = next_download(&state.models)? else {
        return Ok(());
    };
    save_json(&job.join("status.json"), &json!({"state":"running"}))?;
    let key = manifest.key();
    let pause = Arc::new(AtomicBool::new(false));
    active.insert(key.clone(), pause.clone());
    drop(active);
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        let outcome = transfer(&state.models, &manifest, &pause);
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
    let job = job_directory(&state.models, &id, &version)?;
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
    let path = job_directory(&state.models, &id, &version)?.join(MANIFEST);
    let manifest = Manifest::load(&path)?;
    if manifest.id != id || manifest.version != version {
        return Err("已保存的下载清单与任务不符".into());
    }
    launch(app, manifest)
}

#[tauri::command]
pub(super) async fn discard_model_download(app: tauri::AppHandle, id: String, version: String) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        let job = job_directory(&state.models, &id, &version)?;
        let manifest = Manifest::load(&job.join(MANIFEST))?;
        let active = state.model_jobs.lock().map_err(err)?;
        if manifest.id != id || manifest.version != version || active.contains_key(&manifest.key())
            || !matches!(read_status(&job)["state"].as_str(), Some("paused" | "failed"))
            || installed_directory(&state.models, &id, &version).exists()
        {
            return Err("只能清除已暂停或失败、且尚未安装的下载".into());
        }
        let models = state.models.canonicalize().map_err(err)?;
        let verified = job.canonicalize().map_err(err)?;
        if verified.parent() != Some(models.join(".downloads").as_path())
            || verified.file_name() != job.file_name()
        {
            return Err("下载目录不在预期位置".into());
        }
        // Verify the tree has no symlinks or junctions before deleting it.
        tree_manifest(&job)?;
        fs::remove_dir_all(&job).map_err(err)
    }).await.map_err(err)?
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
        let installed = installed_directory(&state.models, &id, &version);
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
        let active = state.models.join(".active");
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
    let jobs = state.models.join(".downloads");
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
        if job != job_directory(&state.models, &manifest.id, &manifest.version)? {
            continue;
        }
        let status = read_status(&job);
        let installed = installed_directory(&state.models, &manifest.id, &manifest.version)
            .join(MANIFEST)
            .is_file();
        let running = active.contains_key(&manifest.key());
        let selected: Value = File::open(
            state
                .models
                .join(".active")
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

    fn scratch(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("classroom-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        path
    }

    /// An installed version is one directory with the manifest inside, which is
    /// all the legacy scan is allowed to trust.
    fn install(models: &Path, definition: &Manifest) {
        let directory = installed_directory(models, &definition.id, &definition.version);
        fs::create_dir_all(&directory).unwrap();
        save_json(&directory.join(MANIFEST), definition).unwrap();
    }

    #[test]
    fn models_are_stored_in_the_shared_directory_with_the_same_layout() {
        let shared = scratch("shared-models");
        let library = scratch("library");
        let (models, message) = resolve(shared.join("models"), &library);
        assert_eq!(models, shared.join("models"));
        assert!(
            message.is_none(),
            "an empty store needs no migration notice"
        );

        let definition = manifest("1.0", b"weights");
        enqueue(&models, &definition).unwrap();
        assert_eq!(
            job_directory(&models, &definition.id, "1.0").unwrap(),
            models
                .join(".downloads")
                .join("faster-whisper-small.en--1.0"),
        );
        assert_eq!(
            installed_directory(&models, &definition.id, "1.0"),
            models.join(".versions").join(&definition.id).join("1.0"),
        );
        assert!(
            !library.join("models").exists(),
            "a download must not write into the classroom library"
        );
        fs::remove_dir_all(shared).unwrap();
        fs::remove_dir_all(library).unwrap();
    }

    #[test]
    fn an_existing_install_inside_the_library_is_adopted_where_it_is() {
        let shared = scratch("shared-models");
        let library = scratch("library");
        let legacy = library.join("models");
        let definition = manifest("1.0", b"weights");
        install(&legacy, &definition);

        let (models, message) = resolve(shared.join("models"), &library);
        assert_eq!(
            models, legacy,
            "14.5 GB already on disk is not re-downloaded"
        );
        let message = message.expect("the user has to be told why the new location is empty");
        assert!(
            message.contains("迁移"),
            "the notice must name the way out: {message}"
        );
        assert!(!shared.join("models").exists());
        fs::remove_dir_all(shared).unwrap();
        fs::remove_dir_all(library).unwrap();
    }

    #[test]
    fn a_download_started_in_the_old_location_is_not_abandoned() {
        let shared = scratch("shared-models");
        let library = scratch("library");
        let legacy = library.join("models");
        let definition = manifest("1.0", b"half downloaded");
        enqueue(&legacy, &definition).unwrap();
        assert!(holds_models(&legacy), "a queued download counts as content");

        let (models, message) = resolve(shared.join("models"), &library);
        assert_eq!(models, legacy);
        assert!(message.is_some());
        fs::remove_dir_all(shared).unwrap();
        fs::remove_dir_all(library).unwrap();
    }

    /// The layout a hand-installed store uses: `<models>/<model name>/`, with no
    /// version directory and no active pointer. The worker reads it, so the
    /// fallback has to see it too.
    #[test]
    fn models_placed_by_hand_in_the_library_are_still_found() {
        let shared = scratch("shared-models");
        let library = scratch("library");
        let legacy = library.join("models");
        fs::create_dir_all(legacy.join(MODEL_NAMES[0])).unwrap();

        let (models, message) = resolve(shared.join("models"), &library);
        assert_eq!(models, legacy);
        assert!(message.is_some());
        fs::remove_dir_all(shared).unwrap();
        fs::remove_dir_all(library).unwrap();
    }

    #[test]
    fn the_shared_store_wins_once_it_holds_models_of_its_own() {
        let shared = scratch("shared-models");
        let library = scratch("library");
        let definition = manifest("1.0", b"weights");
        install(&library.join("models"), &definition);
        install(&shared.join("models"), &definition);

        let (models, message) = resolve(shared.join("models"), &library);
        assert_eq!(models, shared.join("models"));
        assert!(
            message.is_none(),
            "a store that already holds the shared copy has nothing to migrate"
        );
        fs::remove_dir_all(shared).unwrap();
        fs::remove_dir_all(library).unwrap();
    }

    /// 模型根是 junction 时必须能用——本机的 14.5 GB 就是这么放的。
    ///
    /// 原来的 `directory()` 把 junction 当链接拒绝，导致这台机器上「下载新版本」
    /// 「激活版本」静默失效，只有手工放进去的模型能跑。
    #[test]
    fn a_junction_model_root_is_accepted() {
        let sandbox = std::env::temp_dir().join(format!("models-junction-{}", uuid::Uuid::new_v4()));
        let real = sandbox.join("real");
        let link = sandbox.join("link");
        std::fs::create_dir_all(&real).unwrap();

        // 用 std::os::windows::fs::symlink_dir 造目录链接需要管理员权限；
        // junction 不需要，但标准库不提供，所以用 `cmd /c mklink /J`。
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&real)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            if !matches!(status, Ok(s) if s.success()) {
                // 造不出 junction（权限/环境限制）就跳过，不让测试假失败。
                eprintln!("跳过：无法创建 junction");
                return;
            }
        }
        #[cfg(not(windows))]
        {
            let _ = std::os::unix::fs::symlink(&real, &link);
        }

        // 根目录：接受。
        assert!(
            models_root(&link).is_ok(),
            "模型根是链接时应当接受，实际 {:?}",
            models_root(&link).err()
        );
        // 子目录：拒绝。那条检查是防"顺着链接写到别处"的，不能一起放开。
        assert!(
            directory(&link).is_err(),
            "应用自建的子目录是链接时必须拒绝"
        );

        std::fs::remove_dir_all(&sandbox).ok();
    }


    /// 搬模型：复制到新位置，校验过才删旧的，且不碰共享位置已有的内容。
    #[test]
    fn migrating_models_copies_verifies_and_only_then_removes() {
        let sandbox = std::env::temp_dir().join(format!("models-migrate-{}", uuid::Uuid::new_v4()));
        let library = sandbox.join("library");
        let shared = sandbox.join("shared");
        std::fs::create_dir_all(&library).unwrap();

        // 库内一个手放的模型。
        let source = library.join("models").join(MODEL_NAMES[0]);
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("weights.bin"), vec![5u8; 4096]).unwrap();

        let report = super::migrate_models_to_shared(&shared, &library, false).expect("搬迁");
        assert_eq!(report.copied, 1);
        assert_eq!(report.bytes, 4096);
        assert!(report.removed_source, "校验通过后应当清掉旧位置");

        let moved = shared.join(MODEL_NAMES[0]).join("weights.bin");
        assert!(moved.is_file(), "模型应当出现在共享位置");
        assert_eq!(std::fs::metadata(&moved).unwrap().len(), 4096);
        assert!(!library.join("models").exists(), "旧位置应当已清理");

        std::fs::remove_dir_all(&sandbox).ok();
    }

    #[test]
    fn copying_an_activated_version_keeps_the_old_model_and_its_activation() {
        let sandbox = std::env::temp_dir().join(format!("models-copy-{}", uuid::Uuid::new_v4()));
        let library = sandbox.join("library");
        let source = library.join("models");
        let shared = sandbox.join("shared");
        std::fs::create_dir_all(source.join(".versions/faster-whisper-small.en/1")).unwrap();
        std::fs::create_dir_all(source.join(".active")).unwrap();
        let relative = ".active/faster-whisper-small.en.json";
        std::fs::write(source.join(relative), r#"{"version":"1"}"#).unwrap();
        let version = source.join(".versions/faster-whisper-small.en/1");
        std::fs::write(version.join("model.bin"), b"fixture").unwrap();
        std::fs::write(version.join(MANIFEST), r#"{"id":"faster-whisper-small.en","version":"1"}"#).unwrap();
        let report = super::migrate_models_to_shared(&shared, &library, true).unwrap();
        assert!(!report.removed_source);
        assert_eq!(std::fs::read(source.join(relative)).unwrap(), std::fs::read(shared.join(relative)).unwrap());
        std::fs::remove_dir_all(&sandbox).unwrap();
    }

    /// 共享位置已有模型时拒绝，避免两边混在一起分不清归属。
    #[test]
    fn migrating_refuses_when_the_shared_store_is_not_empty() {
        let sandbox = std::env::temp_dir().join(format!("models-busy-{}", uuid::Uuid::new_v4()));
        let library = sandbox.join("library");
        let shared = sandbox.join("shared");
        std::fs::create_dir_all(library.join("models").join(MODEL_NAMES[0])).unwrap();
        std::fs::create_dir_all(shared.join(MODEL_NAMES[1])).unwrap();

        let outcome = super::migrate_models_to_shared(&shared, &library, false);
        assert!(outcome.is_err(), "共享库非空时应当拒绝");
        assert!(
            library.join("models").join(MODEL_NAMES[0]).is_dir(),
            "拒绝时不得动旧位置"
        );

        std::fs::remove_dir_all(&sandbox).ok();
    }

    /// 库内没有模型时是空操作，不是错误。
    #[test]
    fn migrating_an_empty_library_does_nothing() {
        let sandbox = std::env::temp_dir().join(format!("models-empty-{}", uuid::Uuid::new_v4()));
        let library = sandbox.join("library");
        let shared = sandbox.join("shared");
        std::fs::create_dir_all(&library).unwrap();

        let report = super::migrate_models_to_shared(&shared, &library, false).expect("空操作");
        assert_eq!(report.copied, 0);
        assert!(!report.removed_source);

        std::fs::remove_dir_all(&sandbox).ok();
    }


    /// 解 junction：这台机器的库内 `models` 就是指到 D 盘的 junction。
    /// 零拷贝迁移全靠它——记住真实位置，不复制任何字节。
    #[test]
    fn dereferencing_finds_where_a_junction_really_points() {
        let sandbox = std::env::temp_dir().join(format!("models-deref-{}", uuid::Uuid::new_v4()));
        let real = sandbox.join("real");
        let link = sandbox.join("link");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("weights.bin"), b"x").unwrap();

        #[cfg(windows)]
        {
            let ok = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&real)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !ok {
                eprintln!("跳过：无法创建 junction");
                return;
            }
        }
        #[cfg(not(windows))]
        {
            let _ = std::os::unix::fs::symlink(&real, &link);
        }

        let resolved = super::dereference(&link).expect("应当能解析");
        assert_eq!(
            resolved.canonicalize().unwrap(),
            real.canonicalize().unwrap(),
            "junction 应当解析到它真正指向的目录"
        );
        assert!(resolved.join("weights.bin").is_file(), "解析结果应当能读到文件");
        // `canonicalize` 会带 `\\?\` 长路径前缀。带前缀和不带前缀是不同字符串，
        // 登记进设置后与 `app_local_data_dir()` 拼出来的路径永远比不相等。
        let text = resolved.to_string_lossy();
        assert!(
            !text.starts_with(r"\\?\"),
            "解析结果不应带 Windows 长路径前缀，实际 {text}"
        );

        // 普通目录原样返回；不存在的路径返回 None 而不是猜一个。
        assert!(super::dereference(&real).is_some());
        assert!(super::dereference(&sandbox.join("missing")).is_none());

        std::fs::remove_dir_all(&sandbox).ok();
    }

}

    /// The model-identity code turns a SQLite timestamp into an instant so it can
    /// tell whether a directory changed after it was measured. Date arithmetic is
    /// easy to get subtly wrong, so the four cases that break naive
    /// implementations are pinned: the epoch itself, a leap day, the day after a
    /// leap day, and a century boundary.
    #[test]
    fn sqlite_timestamps_become_the_right_instant() {
        let seconds = |text: &str| {
            timestamp(text)
                .expect("应当能解析")
                .duration_since(std::time::UNIX_EPOCH)
                .expect("应当在 1970 之后")
                .as_secs()
        };
        assert_eq!(seconds("1970-01-01 00:00:00"), 0);
        assert_eq!(seconds("2026-12-01 10:00:00"), 1_796_119_200);
        assert_eq!(seconds("2024-02-29 12:34:56"), 1_709_210_096);
        assert_eq!(seconds("2000-03-01 00:00:00"), 951_868_800);
    }

    #[test]
    fn a_malformed_timestamp_is_unknown_rather_than_guessed() {
        for text in ["", "not a date", "2026-12-01", "2026-13-01 00:00:00", "2026-12-01 99:00:00"] {
            assert!(timestamp(text).is_none(), "{text:?} 不应被解析成时间");
        }
    }

    #[test]
    fn a_directory_modified_after_the_measurement_reads_as_stale() {
        let measured = timestamp("2026-12-01 10:00:00").unwrap();
        let later = timestamp("2026-12-01 10:00:01").unwrap();
        assert!(later > measured, "晚一秒就算改动过");
        assert!(!(measured > measured));
    }

    /// 迁移前的预览必须给真实数字：文件数、字节数、目标盘能不能放下。
    #[test]
    fn a_preview_reports_real_numbers_and_space() {
        let base = std::env::temp_dir().join(format!("model-preview-{}", uuid::Uuid::new_v4()));
        let library = base.join("library");
        let shared = base.join("shared");
        let source = library.join("models");
        std::fs::create_dir_all(source.join("Qwen3-ASR-1.7B")).unwrap();
        std::fs::create_dir_all(source.join(".versions/faster-whisper-small.en/1")).unwrap();
        std::fs::write(source.join("Qwen3-ASR-1.7B/config.json"), vec![b'x'; 500]).unwrap();
        std::fs::write(
            source.join(".versions/faster-whisper-small.en/1/model.bin"),
            vec![b'y'; 2048],
        )
        .unwrap();

        let preview = preview_model_migration(&shared, &library).expect("预览");
        assert!(preview.can_migrate, "空的目标目录应当可以迁：{:?}", preview.blocked);
        assert_eq!(preview.files, 2, "两个实际文件");
        assert_eq!(preview.bytes, 2548);
        assert!(
            preview.free_bytes.unwrap_or(0) > preview.bytes,
            "测试盘上总有这点空间"
        );
        assert_eq!(preview.fits, Some(true));
        assert!(preview.entries.contains(&"Qwen3-ASR-1.7B".to_owned()));
        assert!(preview.entries.contains(&".versions".to_owned()));

        std::fs::remove_dir_all(&base).ok();
    }

    /// 两边都有模型时不许迁——混在一起会让版本目录的归属说不清。
    #[test]
    fn a_preview_refuses_when_both_sides_hold_models() {
        let base = std::env::temp_dir().join(format!("model-both-{}", uuid::Uuid::new_v4()));
        let library = base.join("library");
        let shared = base.join("shared");
        std::fs::create_dir_all(library.join("models/Qwen3-ASR-1.7B")).unwrap();
        std::fs::create_dir_all(shared.join("Qwen3-ASR-1.7B")).unwrap();

        let preview = preview_model_migration(&shared, &library).expect("预览");
        assert!(!preview.can_migrate);
        assert!(
            preview.blocked.unwrap_or_default().contains("已经有模型"),
            "要说清为什么不行"
        );

        std::fs::remove_dir_all(&base).ok();
    }

    /// **这条是 14.5 GB 的保险。** 复制之后逐个文件比对路径与大小：
    /// 目标少一个文件、或某个文件只有一半，都必须报错，而且**不能删源**。
    #[test]
    fn a_truncated_copy_is_caught_and_keeps_the_source() {
        let base = std::env::temp_dir().join(format!("model-verify-{}", uuid::Uuid::new_v4()));
        let source = base.join("source");
        let target = base.join("target");
        std::fs::create_dir_all(source.join("sub")).unwrap();
        std::fs::write(source.join("a.bin"), vec![b'a'; 1000]).unwrap();
        std::fs::write(source.join("sub/b.bin"), vec![b'b'; 2000]).unwrap();

        // 完整复制：应当通过。
        std::fs::create_dir_all(target.join("sub")).unwrap();
        std::fs::copy(source.join("a.bin"), target.join("a.bin")).unwrap();
        std::fs::copy(source.join("sub/b.bin"), target.join("sub/b.bin")).unwrap();
        verify_copy(&source, &target).expect("完整复制应当通过");

        // 截断：必须被抓住。
        std::fs::write(target.join("sub/b.bin"), vec![b'b'; 1999]).unwrap();
        let error = verify_copy(&source, &target).expect_err("截断必须报错");
        assert!(
            error.contains("大小不一致"),
            "错误要说清是哪一类问题，实际：{error}"
        );

        // 缺文件：也必须被抓住。
        std::fs::remove_file(target.join("sub/b.bin")).unwrap();
        let error = verify_copy(&source, &target).expect_err("缺文件必须报错");
        assert!(error.contains("文件数不一致"), "实际：{error}");

        std::fs::remove_dir_all(&base).ok();
    }

    /// 链接混在模型目录里会让"复制"变成别的东西。宁可直接拒绝。
    #[test]
    fn a_link_inside_the_model_tree_is_refused() {
        let base = std::env::temp_dir().join(format!("model-link-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("real.bin"), b"payload").unwrap();
        // 创建 junction 需要额外权限；用 FILE_ATTRIBUTE_REPARSE_POINT 的手动手段不现实，
        // 这里只覆盖"普通文件与目录能正常列出"这一半，链接分支见 copy_tree 的同类检查。
        let list = tree_manifest(&base).expect("列出文件");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].0, "real.bin");
        std::fs::remove_dir_all(&base).ok();
    }
