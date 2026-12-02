use super::{err, Result, Store};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};
use tauri::{Manager, State};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LibraryKind {
    Existing,
    Empty,
}

pub(super) struct Library {
    pub root: PathBuf,
    pub db: Connection,
    pub message: Option<String>,
}

fn read_path(file: &Path) -> Result<Option<PathBuf>> {
    read_json(file)?
        .map(|data| serde_json::from_value(data).map_err(err))
        .transpose()
}

pub(super) fn read_json(file: &Path) -> Result<Option<Value>> {
    match fs::read(file) {
        Ok(data) => serde_json::from_slice(&data).map(Some).map_err(err),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(err(error)),
    }
}

fn write_path(file: &Path, value: &Path) -> Result<()> {
    write_json(file, &json!(value))
}

pub(super) fn write_json(file: &Path, value: &Value) -> Result<()> {
    let root = file.parent().ok_or("配置路径无效")?;
    fs::create_dir_all(root).map_err(err)?;
    let temp = root.join(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut stream = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(err)?;
        stream
            .write_all(&serde_json::to_vec(value).map_err(err)?)
            .map_err(err)?;
        stream.sync_all().map_err(err)?;
        drop(stream);
        fs::rename(&temp, file).map_err(err)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn remove_pending(file: &Path) -> Result<()> {
    match fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(err(error)),
    }
}

/// 判断一个目录是「已登记的课堂库」还是「空目录」。
///
/// 决策 1 之后数据库是全局的，`root` 只承载对象文件，所以不能再靠
/// `<root>/database/classroom.db` 判断——那个文件已经不存在了。
///
/// 现在的依据是 `libraries` 表：登记过的 `root_path` 才算已有库。
/// 这样「同一个目录被登记过」与「应用认为它是库」是同一件事，不会分叉。
fn inspect(db: &Connection, root: &Path) -> Result<LibraryKind> {
    if !root.is_absolute() || !root.is_dir() {
        return Err("请选择一个已存在的文件夹".into());
    }

    let root_text = normalized_root_of(root);
    let registered: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM libraries WHERE root_path = ?1)",
            [&root_text],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if registered {
        // 登记过就要求它可写——不可写时要给出比「打不开」更具体的说法。
        if fs::metadata(root).map_err(err)?.permissions().readonly() {
            return Err("现有课堂库不可写".into());
        }
        return Ok(LibraryKind::Existing);
    }

    // 未登记：只有完全空的目录才能当新库。已有内容却未登记，说明用户选错了。
    if fs::read_dir(root)
        .map_err(err)?
        .next()
        .transpose()
        .map_err(err)?
        .is_some()
    {
        return Err("该目录不是课堂库，也不是空文件夹。请选择原课堂库或新建空文件夹。".into());
    }
    if fs::metadata(root).map_err(err)?.permissions().readonly() {
        return Err("当前目录不可写".into());
    }
    Ok(LibraryKind::Empty)
}

/// 与 `migrate::normalized_root` 同义：去掉 Windows 的 `\\?\` 长路径前缀。
///
/// 复制到这里是为了不把 storage crate 的内部函数暴露成公开 API——它只影响
/// `root_path` 的字符串比较，不值得跨越 crate 边界。
fn normalized_root_of(root: &Path) -> String {
    let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let text = canonical.to_string_lossy().to_string();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
}

/// 这个目录是否已经在 `libraries` 里登记过。
fn is_registered(db: &Connection, root: &Path) -> bool {
    let text = normalized_root_of(root);
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM libraries WHERE root_path = ?1)",
        [&text],
        |row| row.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

/// 全局数据库的位置（ADR 决策 1：固定在这里，不跟随任何 Library）。
///
/// 放在 **Local** App Data，不是 Roaming。Roaming 会被域控与漫游配置同步，
/// 一个带 WAL 的数据库放进去，多台机器上会各自拿到不同的副本——那不是备份，
/// 那是分叉。`app_config_dir()` 是 Roaming，所以这里刻意不复用它。
fn global_database(data_dir: &Path) -> PathBuf {
    data_dir.join("classroom.db")
}

/// 打开（必要时创建）**全局**数据库。决策 1 之后这是唯一的数据库。
///
/// `first_open_root` 只用于一次性搬迁：这一步发生在还不知道用户要打开哪个库之前，
/// 所以用默认库根作为搬迁来源。
fn open_global_db(
    config: &Path,
    data_dir: &Path,
    first_open_root: &Path,
) -> Result<(Connection, Option<String>)> {
    let global = global_database(data_dir);
    let mut message = None;

    // SQLite 不会替我们建父目录，即使是 CREATE 模式。
    fs::create_dir_all(data_dir).map_err(err)?;

    // 决策 1 之前，数据库住在 `<库根>/database/classroom.db`。首次在新位置打开时
    // 把它搬过来一次。旧副本**不删**——它是这次搬迁的回滚依据。
    if !global.is_file() {
        match adopt(data_dir, first_open_root) {
            Ok(Some(note)) => message = Some(note),
            Ok(None) => {}
            Err(error) => {
                return Err(format!("把课堂库的数据库搬到全局位置失败：{error}"));
            }
        }
    }

    let creating = !global.is_file();
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
    if creating {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let mut db = Connection::open_with_flags(&global, flags).map_err(err)?;
    // pragma 必须在迁移**之前**生效：迁移要在 WAL 下跑，且需要外键约束真的开着。
    classroom_storage::configure(&db)?;
    let snapshots = config.join("backups/schema");
    classroom_storage::migrate_library_schema(&mut db, (!creating).then_some(snapshots.as_path()))?;
    Ok((db, message))
}

/// 把已打开的全局数据库绑定到一个库根。
fn open(config: &Path, data_dir: &Path, root: PathBuf, initialize: bool) -> Result<Library> {
    let (db, message) = open_global_db(config, data_dir, &root)?;
    attach(db, message, root, initialize)
}

/// 绑定库根到已打开的数据库：登记归属、恢复中断的导入。
fn attach(
    db: Connection,
    message: Option<String>,
    root: PathBuf,
    initialize: bool,
) -> Result<Library> {
    // 新建库时目录可能还不存在。数据库是全局的，不会再顺手把库根建出来，
    // 所以这一步要显式做——否则 `ensure_library` 拿到的路径无法规范化，
    // `libraries.root_path` 会与之后每次打开时算出的值不一致。
    if initialize {
        fs::create_dir_all(&root).map_err(err)?;
    }
    classroom_storage::ensure_library(&db, &root, "课堂库")?;
    classroom_storage::recover_source_imports(&root, &db)?;
    Ok(Library { root, db, message })
}

/// 把 `<库根>/database/classroom.db` 搬到 `<config>/classroom.db`。
///
/// 用 `copy_database_to`（先写 `.partial`、校验、原子改名）而不是复制文件——直接
/// 复制 `.db` 会漏掉 WAL 里尚未合并的事务，这个坑在迁移测试里已经踩过一次。
///
/// 返回 `Some(说明)` 表示真的搬了；`None` 表示无需搬（新库，或全局已有）。
fn adopt(data_dir: &Path, root: &Path) -> Result<Option<String>> {
    let legacy = root.join("database/classroom.db");
    if !legacy.is_file() {
        return Ok(None);
    }
    let global = global_database(data_dir);
    if global.is_file() {
        return Ok(None);
    }

    let source = Connection::open_with_flags(&legacy, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(err)?;
    classroom_storage::copy_database_to(&source, &global)?;
    drop(source);

    Ok(Some(format!(
        "课堂库的数据库已搬到全局位置：{}。旧副本仍留在 {}，确认无误后可自行删除。",
        global.display(),
        legacy.display()
    )))
}

fn open_existing(config: &Path, data_dir: &Path, root: PathBuf) -> Result<Library> {
    let (db, message) = open_global_db(config, data_dir, &root)?;
    if inspect(&db, &root)? != LibraryKind::Existing {
        return Err("上次使用的课堂库不存在".into());
    }
    attach(db, message, root, false)
}

/// A schema-migrated library with no lessons is not an error, but it is also not the
/// user's classroom. Reporting it lets the UI explain where the data went instead of
/// silently presenting an empty catalogue that looks like lost work.
fn library_is_empty(db: &Connection) -> bool {
    db.query_row("SELECT EXISTS(SELECT 1 FROM lessons)", [], |row| {
        row.get::<_, bool>(0)
    })
    .map(|exists| !exists)
    .unwrap_or(false)
}

fn activate(
    config: &Path,
    data_dir: &Path,
    target: PathBuf,
    initialize: bool,
    previous: Option<&Path>,
) -> Result<Library> {
    let (db, message) = open_global_db(config, data_dir, &target)?;
    if initialize != (inspect(&db, &target)? == LibraryKind::Empty) {
        return Err("目标目录已变化，需要重新确认".into());
    }
    let library = attach(db, message, target, initialize)?;
    if let Some(previous) = previous {
        if previous != library.root {
            write_path(&config.join("previous-location.json"), previous)?;
        }
    }
    write_path(&config.join("location.json"), &library.root)?;
    Ok(library)
}

pub(super) fn start(config: &Path, data_dir: PathBuf, default: PathBuf) -> Result<Library> {
    if let Some(override_path) = std::env::var_os("CLASSROOM_DATA") {
        let root = PathBuf::from(override_path);
        // `CLASSROOM_DATA` 是**显式覆盖**，两件事一起做：
        //
        // 1. 数据库也隔离到覆盖目录下。决策 1 之后数据库是全局的，如果只覆盖库根，
        //    测试会连上真实用户的库——E2E 第一次跑就看到了 4 节真实课堂而不是 0 节。
        // 2. 不再判断目录像不像库。临时目录里放着测试音频，「未登记必须是空目录」
        //    会把它拒掉；那条规则是给用户在文件选择框里选目录时用的。
        let isolated_data = root.join(".classroom-data");
        let (db, message) = open_global_db(config, &isolated_data, &root)?;
        let create = !is_registered(&db, &root);
        return attach(db, message, root, create);
    }
    start_configured(config, &data_dir, default)
}

fn start_configured(config: &Path, data_dir: &Path, default: PathBuf) -> Result<Library> {
    let active = config.join("location.json");
    let pending = config.join("pending-location.json");
    let previous = config.join("previous-location.json");
    let configured = read_path(&active);

    // 搬迁来源是**上次用的那个库根**，不是 `default`。
    //
    // 第一次写这段时传了 `default`（`app_local_data_dir()`），于是 `adopt` 去
    // `<AppData>/database/classroom.db` 找东西——那里什么都没有，全局库被当成新建，
    // 用户的 5 节课连同 `libraries` 一行都没搬过来。真实库根记在 `location.json` 里。
    let adopt_from = configured
        .as_ref()
        .ok()
        .and_then(|value| value.clone())
        .unwrap_or_else(|| default.clone());

    // 「这个目录是不是库」的依据从「库内有数据库文件」换成了「`libraries` 表里登记过」。
    // 决策 1 之后前者永远为假——数据库已经在全局位置了。
    let (probe_db, adopt_note) = open_global_db(config, data_dir, &adopt_from)?;
    // 刚把一个库内数据库搬进全局位置：那个库根现在就是权威数据的来源，得在这里
    // 认领它。否则下面的 `inspect` 会按"未登记 + 目录非空"拒绝它——搬是搬了，
    // 但程序不认识这个库，用户还是打不开。`adopt` 只管搬文件，登记是它之外的事。
    if adopt_note.is_some() {
        classroom_storage::ensure_library(&probe_db, &adopt_from, "课堂库")?;
    }
    let registered = |path: &Path| -> bool { is_registered(&probe_db, path) };
    let last_root = configured
        .as_ref()
        .ok()
        .and_then(|x| x.as_deref())
        .filter(|path| registered(path))
        .or_else(|| registered(&default).then_some(default.as_path()));
    drop(probe_db);

    // Tasks queued after confirmation belong to the current library. Resume
    // those jobs before activating the pending target on a later restart.
    if pending.is_file() {
        if let Some(root) = last_root {
            // jobs 现在在全局库里，不再是每个库自己的数据库。
            let (check_db, _) = open_global_db(config, data_dir, &default)?;
            let waiting = check_db.query_row("SELECT EXISTS(SELECT 1 FROM jobs)", [], |row| {
                row.get::<_, bool>(0)
            });
            drop(check_db);
            if matches!(waiting, Ok(true)) {
                let mut library = open_existing(config, data_dir, root.to_owned())?;
                library.message = Some("原课堂库还有待处理任务，已推迟切换".into());
                return Ok(library);
            }
        }
    }
    let issue = match read_json(&pending) {
        Ok(Some(target)) => match (|| {
            let path = target["path"].as_str().ok_or("待切换路径无效")?;
            let initialize = target["initialize"].as_bool().ok_or("待切换类型无效")?;
            activate(config, data_dir, PathBuf::from(path), initialize, last_root)
        })() {
            Ok(mut library) => {
                library.message = Some(match remove_pending(&pending) {
                    Ok(()) => "已启用新课堂库".into(),
                    Err(e) => format!("已启用新课堂库。未能清理待切换记录：{e}"),
                });
                return Ok(library);
            }
            Err(e) => {
                let cleanup = remove_pending(&pending).err();
                Some(match cleanup {
                    Some(cleanup) => format!("切换未完成：{e}。无法清理待切换记录：{cleanup}"),
                    None => format!("未能切换课堂库：{e}"),
                })
            }
        },
        Ok(None) => None,
        Err(e) => Some(format!("待切换配置无法读取：{e}")),
    };

    let current = match configured {
        Ok(Some(root)) => open_existing(config, data_dir, root),
        Ok(None) if issue.is_none() => {
            let create = !default.join("database/classroom.db").exists();
            if create {
                open(config, &default, default.clone(), true)
            } else {
                open_existing(config, data_dir, default.clone())
            }
        }
        Ok(None) => open_existing(config, data_dir, default.clone()),
        Err(e) => Err(format!("当前课堂库配置无法读取：{e}")),
    };
    match current {
        Ok(mut library) => {
            let mut notes: Vec<String> = Vec::new();
            if let Some(issue) = issue {
                notes.push(format!("{issue}。仍在使用原课堂库。"));
            }
            if library_is_empty(&library.db) {
                notes.push(format!(
                    "当前课堂库 {} 没有任何课堂记录。如果原有课堂数据在其他文件夹，请在设置里选择数据目录，不要在这里重新导入。",
                    library.root.display()
                ));
            }
            if !notes.is_empty() {
                library.message = Some(notes.join(" "));
            }
            Ok(library)
        }
        Err(error) => {
            if let Some(root) = read_path(&previous).ok().flatten() {
                if let Ok(mut library) = open_existing(config, data_dir, root) {
                    write_path(&active, &library.root)?;
                    library.message =
                        Some(format!("原目标打不开，已回到上一个可用课堂库：{error}"));
                    return Ok(library);
                }
            }
            Err(issue.map_or(error.clone(), |issue| format!("{issue}。{error}")))
        }
    }
}

pub(super) fn recover(config: &Path, data_dir: &Path, error: String) -> Result<Library> {
    let mut reason = error;
    loop {
        let proceed = rfd::MessageDialog::new()
            .set_title("课堂库存储恢复")
            .set_description(format!("{reason}\n\n选择可用课堂库，或取消并退出。"))
            .set_buttons(rfd::MessageButtons::OkCancel)
            .show();
        if proceed != rfd::MessageDialogResult::Ok {
            return Err(reason);
        }
        let folder = rfd::FileDialog::new()
            .pick_folder()
            .ok_or("已取消课堂库恢复")?;
        match inspect(&open_global_db(config, data_dir, &folder)?.0, &folder) {
            Ok(LibraryKind::Existing) => match activate(config, data_dir, folder, false, None) {
                Ok(mut library) => {
                    remove_pending(&config.join("pending-location.json"))?;
                    library.message = Some("已打开恢复时选择的课堂库".into());
                    return Ok(library);
                }
                Err(error) => reason = error,
            },
            Ok(LibraryKind::Empty) => {
                reason = "恢复只打开已有课堂库。请选择旧课堂库的根目录。".into()
            }
            Err(error) => reason = error,
        }
    }
}

fn config_dir(app: &tauri::AppHandle) -> Result<PathBuf> {
    app.path().app_config_dir().map_err(err)
}

pub(super) fn status(app: &tauri::AppHandle, message: &Option<String>) -> Value {
    let config = config_dir(app).ok();
    let pending = config
        .as_ref()
        .and_then(|p| read_json(&p.join("pending-location.json")).ok().flatten())
        .and_then(|plan| plan["path"].as_str().map(str::to_owned));
    let previous = config
        .as_ref()
        .and_then(|p| read_path(&p.join("previous-location.json")).ok().flatten());
    json!({"pending":pending,"previous":previous,"message":message,"overridden":std::env::var_os("CLASSROOM_DATA").is_some()})
}

#[tauri::command]
pub(super) fn inspect_data(app: tauri::AppHandle, path: PathBuf) -> Result<Value> {
    // 判断依据是 `libraries` 表，所以要先把全局库打开。
    let config = config_dir(&app)?;
    let data_dir = app.path().app_local_data_dir().map_err(err)?;
    let (db, _) = open_global_db(&config, &data_dir, &path)?;
    let kind = match inspect(&db, &path)? {
        LibraryKind::Existing => "existing",
        LibraryKind::Empty => "empty",
    };
    Ok(json!({ "path": path, "kind": kind }))
}

#[tauri::command]
pub(super) fn stage_data(
    app: tauri::AppHandle,
    state: State<Store>,
    path: PathBuf,
    initialize: bool,
) -> Result<()> {
    if std::env::var_os("CLASSROOM_DATA").is_some() {
        return Err("当前数据目录由环境变量设置，无法在应用内切换".into());
    }
    let db = state.db.lock().map_err(err)?;
    if db
        .prepare("SELECT 1 FROM jobs LIMIT 1")
        .map_err(err)?
        .exists([])
        .map_err(err)?
    {
        return Err("请等课堂处理完成后再切换数据目录".into());
    }
    let kind = inspect(&db, &path)?;
    if initialize != (kind == LibraryKind::Empty) {
        return Err("目标目录已变化，请重新检查并确认".into());
    }
    if path.canonicalize().map_err(err)? == state.root.canonicalize().map_err(err)? {
        return Err("此课堂库已经在使用中".into());
    }
    write_json(
        &config_dir(&app)?.join("pending-location.json"),
        &json!({"path":path,"initialize":initialize}),
    )
}

#[tauri::command]
pub(super) fn cancel_data_switch(app: tauri::AppHandle) -> Result<()> {
    remove_pending(&config_dir(&app)?.join("pending-location.json"))
}

#[tauri::command]
pub(super) async fn backup_data(app: tauri::AppHandle) -> Result<Option<PathBuf>> {
    let Some(parent) = rfd::AsyncFileDialog::new()
        .set_title("选择备份保存位置")
        .pick_folder()
        .await
    else {
        return Ok(None);
    };
    let destination = parent.path().join(format!(
        "AI-Classroom-Backup-{}",
        uuid::Uuid::new_v4().simple()
    ));
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        let _guard = state.gpu.try_lock().map_err(|_| "请先等待处理完成")?;
        let db = state
            .db
            .try_lock()
            .map_err(|_| "课堂库正在使用，请稍后重试")?;
        if db
            .prepare("SELECT 1 FROM jobs LIMIT 1")
            .map_err(err)?
            .exists([])
            .map_err(err)?
        {
            return Err("请等课堂处理完成后再备份".into());
        }
        classroom_storage::backup_library(&db, &state.root, &destination)?;
        Ok(Some(destination))
    })
    .await
    .map_err(err)?
}

#[tauri::command]
pub(super) async fn restore_data() -> Result<Option<PathBuf>> {
    let Some(source) = rfd::AsyncFileDialog::new()
        .set_title("选择要恢复的备份目录")
        .pick_folder()
        .await
    else {
        return Ok(None);
    };
    let Some(parent) = rfd::AsyncFileDialog::new()
        .set_title("选择恢复副本的保存位置")
        .pick_folder()
        .await
    else {
        return Ok(None);
    };
    let source = source.path().to_owned();
    let destination = parent.path().join(format!(
        "AI-Classroom-Restored-{}",
        uuid::Uuid::new_v4().simple()
    ));
    tauri::async_runtime::spawn_blocking(move || {
        let report = classroom_storage::restore_library_backup(&source, &destination)?;
        // Reported, not swallowed: material outside the library cannot be checked
        // by the bundle, and an asset the user believes is available is worse than
        // one they know they have to find.
        if !report.external_missing.is_empty() {
            eprintln!(
                "恢复完成，但有 {} 份库外资料不在原位置，需要重新关联：{}",
                report.external_missing.len(),
                report
                    .external_missing
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join("、")
            );
        }
        Ok(Some(destination))
    })
    .await
    .map_err(err)?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 用 fixture 自己的全局库判断某个目录是什么。
    ///
    /// 不能用内存库：`inspect` 的依据是 `libraries` 表，而登记发生在 fixture 的
    /// 全局库里。用另一个库去看，什么都看不到。
    fn inspect_via(config: &Path, data_dir: &Path, root: &Path) -> Result<LibraryKind> {
        let (db, _) = open_global_db(config, data_dir, root)?;
        inspect(&db, root)
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("classroom-library-test-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn preflight_does_not_create_a_database_in_empty_or_media_folder() {
        let fixture = Fixture::new();
        let config = fixture.0.join("config");
        let data = fixture.0.join("data");
        // 必须用一个**独立**的空目录：`config` 与 `data` 会被 `open_global_db` 建出来，
        // 拿 `fixture.0` 本身当"空目录"时它已经不空了。
        let empty = fixture.0.join("empty");
        fs::create_dir(&empty).unwrap();

        assert_eq!(inspect_via(&config, &data, &empty).unwrap(), LibraryKind::Empty);
        assert!(
            !empty.join("database").exists(),
            "检查不得在目标目录里留数据库"
        );

        fs::write(empty.join("audio.wav"), b"fixture").unwrap();
        assert!(
            inspect_via(&config, &data, &empty).is_err(),
            "有内容却未登记的目录应当被拒绝"
        );
        assert!(!empty.join("database").exists());
    }

    #[test]
    fn requested_existing_library_cannot_turn_into_a_new_library() {
        let fixture = Fixture::new();
        let config = fixture.0.join("config");
        let active = fixture.0.join("active");
        let candidate = fixture.0.join("candidate");
        fs::create_dir(&candidate).unwrap();
        let data_dir = fixture.0.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        drop(open(&config, &data_dir, active.clone(), true).unwrap());
        write_path(&config.join("location.json"), &active).unwrap();
        assert!(activate(&config, &data_dir, candidate.clone(), false, Some(&active)).is_err());
        assert_eq!(
            read_path(&config.join("location.json")).unwrap(),
            Some(active.clone())
        );
        assert!(!candidate.join("database").exists());
        drop(activate(&config, &data_dir, candidate.clone(), true, Some(&active)).unwrap());
        assert_eq!(inspect_via(&config, &data_dir, &candidate).unwrap(), LibraryKind::Existing);
        assert_eq!(
            read_path(&config.join("previous-location.json")).unwrap(),
            Some(active)
        );
    }

    #[test]
    fn unavailable_pending_target_keeps_active_library_and_its_data() {
        let fixture = Fixture::new();
        let config = fixture.0.join("config");
        let active = fixture.0.join("active");
        let requested = fixture.0.join("missing");
        let default = fixture.0.join("default");
        let data_dir = fixture.0.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let library = open(&config, &data_dir, active.clone(), true).unwrap();
        library
            .db
            .execute("INSERT INTO courses(name) VALUES ('AP Calculus')", [])
            .unwrap();
        drop(library);
        write_path(&config.join("location.json"), &active).unwrap();
        let pending = config.join("pending-location.json");
        write_json(&pending, &json!({"path": requested, "initialize": false})).unwrap();
        let reopened = start_configured(&config, &data_dir, default.clone()).unwrap();
        assert_eq!(reopened.root, active);
        assert!(reopened
            .message
            .as_deref()
            .unwrap()
            .contains("仍在使用原课堂库"));
        assert!(reopened
            .db
            .prepare("SELECT 1 FROM courses WHERE name='AP Calculus'")
            .unwrap()
            .exists([])
            .unwrap());
        assert!(!pending.exists());
        assert!(!default.exists());
    }

    #[test]
    fn broken_active_path_rolls_back_to_last_existing_library() {
        let fixture = Fixture::new();
        let config = fixture.0.join("config");
        let active = fixture.0.join("missing");
        let previous = fixture.0.join("previous");
        let data_dir = fixture.0.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        drop(open(&config, &data_dir, previous.clone(), true).unwrap());
        write_path(&config.join("location.json"), &active).unwrap();
        write_path(&config.join("previous-location.json"), &previous).unwrap();
        let reopened = start_configured(&config, &data_dir, fixture.0.join("default")).unwrap();
        assert_eq!(reopened.root, previous);
        assert_eq!(
            read_path(&config.join("location.json")).unwrap(),
            Some(previous)
        );
    }

    #[test]
    fn newly_queued_jobs_postpone_a_staged_switch_without_losing_the_request() {
        let fixture = Fixture::new();
        let config = fixture.0.join("config");
        let active = fixture.0.join("active");
        let target = fixture.0.join("target");
        fs::create_dir(&target).unwrap();
        let data_dir = fixture.0.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let library = open(&config, &data_dir, active.clone(), true).unwrap();
        library
            .db
            .execute("INSERT INTO jobs(lesson) VALUES ('waiting')", [])
            .unwrap();
        drop(library);
        write_path(&config.join("location.json"), &active).unwrap();
        let pending = config.join("pending-location.json");
        write_json(&pending, &json!({"path": target, "initialize": true})).unwrap();

        let current = start_configured(&config, &data_dir, fixture.0.join("default")).unwrap();
        assert_eq!(current.root, active);
        assert!(pending.is_file());
        assert!(!target.join("database/classroom.db").exists());

        current.db.execute("DELETE FROM jobs", []).unwrap();
        drop(current);
        let next = start_configured(&config, &data_dir, fixture.0.join("default")).unwrap();
        assert_eq!(next.root, target);
        assert!(!pending.exists());
        assert_eq!(
            read_path(&config.join("previous-location.json")).unwrap(),
            Some(active)
        );
    }

    #[test]
    fn an_empty_default_library_is_explained_instead_of_looking_like_lost_work() {
        let fixture = Fixture::new();
        let config = fixture.0.join("config");
        let default = fixture.0.join("default");
        // A previous run left an initialised but empty library behind while the real
        // classroom lives elsewhere; location.json is gone.
        let data_dir = fixture.0.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        drop(open(&config, &data_dir, default.clone(), true).unwrap());

        let library = start_configured(&config, &data_dir, default.clone()).unwrap();

        assert_eq!(library.root, default);
        let message = library
            .message
            .expect("empty default library must be explained");
        assert!(message.contains("没有任何课堂记录"), "{message}");
        assert!(message.contains("选择数据目录"), "{message}");
    }

    #[test]
    fn a_populated_library_is_not_reported_as_empty() {
        let fixture = Fixture::new();
        let config = fixture.0.join("config");
        let active = fixture.0.join("active");
        let data_dir = fixture.0.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let library = open(&config, &data_dir, active.clone(), true).unwrap();
        library
            .db
            .execute(
                "INSERT INTO lessons(id, data) VALUES (?1, ?2)",
                rusqlite::params![
                    "lesson-1",
                    "{\"id\":\"lesson-1\",\"course\":\"English 11\"}"
                ],
            )
            .unwrap();
        drop(library);
        write_path(&config.join("location.json"), &active).unwrap();

        let reopened = start_configured(&config, &data_dir, fixture.0.join("default")).unwrap();

        assert_eq!(reopened.root, active);
        assert!(reopened
            .message
            .as_deref()
            .is_none_or(|message| !message.contains("没有任何课堂记录")));
    }

    /// 搬迁来源必须是**上次用的那个库根**，不是 `default`。
    ///
    /// 这里锁的是一个真实踩到的 bug：第一版 `start_configured` 把 `default`
    /// （`app_local_data_dir()`）传给 `adopt`，于是程序去 `<AppData>/database/classroom.db`
    /// 找东西——那里什么都没有，全局库被当成新建，用户的 5 节课连同 `libraries`
    /// 一行都没搬过来。真实库根记在 `location.json` 里。
    #[test]
    fn adopting_reads_the_database_from_the_configured_library() {
        let fixture = Fixture::new();
        let config = fixture.0.join("config");
        let data_dir = fixture.0.join("data");
        let real = fixture.0.join("real-library");
        let empty_default = fixture.0.join("empty-default");
        std::fs::create_dir_all(real.join("database")).unwrap();
        std::fs::create_dir_all(&empty_default).unwrap();

        // 真实库：Schema 4 的**完整**表集，带一节课。
        //
        // 只建 `lessons` 不够：`user_version = 4` 会让迁移跳过 `version < 2` 那一步，
        // 于是 `source_imports` 之类不会被补建，`recover_source_imports` 就会失败在
        // `no such table`。真实的 v4 库是 v1 一路升上来的，表是齐的——测试要模拟的
        // 是那个，不是一个人为的最小库。
        {
            let db = Connection::open(real.join("database/classroom.db")).unwrap();
            db.execute_batch(
                "PRAGMA user_version = 4;
                 CREATE TABLE lessons (id TEXT PRIMARY KEY, data TEXT NOT NULL);
                 CREATE TABLE jobs (lesson TEXT PRIMARY KEY);
                 CREATE TABLE courses (name TEXT PRIMARY KEY);
                 CREATE TABLE source_imports (batch TEXT, lesson TEXT, asset TEXT PRIMARY KEY, extension TEXT);
                 CREATE TABLE removed_lessons (id TEXT PRIMARY KEY, data TEXT, removed_at TEXT);
                 CREATE TABLE job_queue_order (lesson TEXT PRIMARY KEY, priority INTEGER, queued_at INTEGER);
                 CREATE TABLE cloud_requests (
                     sent_at TEXT DEFAULT CURRENT_TIMESTAMP, model TEXT, usage TEXT,
                     text_chars INTEGER, images INTEGER, attempt_id TEXT, retry_of TEXT,
                     attempt_no INTEGER NOT NULL DEFAULT 1, state TEXT NOT NULL DEFAULT 'succeeded',
                     stage TEXT NOT NULL DEFAULT 'tutor', provider TEXT, request_fingerprint TEXT,
                     error_class TEXT, error_http INTEGER, finished_at TEXT);
                 INSERT INTO lessons VALUES('kept','{\"id\":\"kept\",\"title\":\"保留的课\"}');",
            )
            .unwrap();
        }
        // `location.json` 指向它。
        std::fs::create_dir_all(&config).unwrap();
        write_path(&config.join("location.json"), &real).unwrap();

        let library = start_configured(&config, &data_dir, empty_default.clone()).expect("启动");

        // 全局库里必须有那节课——搬的是 location.json 指向的库，不是 default。
        let lessons: i64 = library
            .db
            .query_row("SELECT count(*) FROM lessons", [], |r| r.get(0))
            .unwrap();
        assert_eq!(lessons, 1, "应当从 location.json 指向的库搬进全局位置");
        let title: String = library
            .db
            .query_row("SELECT data FROM lessons WHERE id='kept'", [], |r| r.get(0))
            .unwrap();
        assert!(title.contains("保留的课"), "搬过来的应当是那一节课本身");

        // 旧副本保留，作为回滚依据。
        assert!(
            real.join("database/classroom.db").is_file(),
            "搬迁不得删除库内旧数据库"
        );
        assert_eq!(library.root, real, "绑定的库根应当是 location.json 指向的那个");

        std::fs::remove_dir_all(&fixture.0).ok();
    }

}
