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

fn inspect(root: &Path) -> Result<LibraryKind> {
    if !root.is_absolute() || !root.is_dir() {
        return Err("请选择一个已存在的文件夹".into());
    }
    let database = root.join("database/classroom.db");
    if database.is_file() {
        let db = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| format!("无法读取现有课堂库：{e}"))?;
        db.prepare("SELECT id, data FROM lessons LIMIT 1")
            .map_err(|e| format!("无法识别课堂数据库：{e}"))?
            .exists([])
            .map_err(err)?;
        OpenOptions::new()
            .write(true)
            .open(database)
            .map_err(|e| format!("现有课堂库不可写：{e}"))?;
        return Ok(LibraryKind::Existing);
    }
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

fn open(root: PathBuf, initialize: bool) -> Result<Library> {
    let dir = root.join("database");
    if initialize {
        fs::create_dir_all(&dir).map_err(err)?;
    }
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
    if initialize {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let mut db = Connection::open_with_flags(dir.join("classroom.db"), flags).map_err(err)?;
    // pragma 必须在迁移**之前**生效：迁移要在 WAL 下跑，且需要外键约束真的开着。
    classroom_storage::configure(&db)?;
    let snapshots = root.join("backups/schema");
    classroom_storage::migrate_library_schema(
        &mut db,
        (!initialize).then_some(snapshots.as_path()),
    )?;
    classroom_storage::recover_source_imports(&root, &db)?;
    Ok(Library {
        root,
        db,
        message: None,
    })
}

fn open_existing(root: PathBuf) -> Result<Library> {
    if inspect(&root)? != LibraryKind::Existing {
        return Err("上次使用的课堂库不存在".into());
    }
    open(root, false)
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
    target: PathBuf,
    initialize: bool,
    previous: Option<&Path>,
) -> Result<Library> {
    if initialize != (inspect(&target)? == LibraryKind::Empty) {
        return Err("目标目录已变化，需要重新确认".into());
    }
    let library = open(target, initialize)?;
    if let Some(previous) = previous {
        if previous != library.root {
            write_path(&config.join("previous-location.json"), previous)?;
        }
    }
    write_path(&config.join("location.json"), &library.root)?;
    Ok(library)
}

pub(super) fn start(config: &Path, default: PathBuf) -> Result<Library> {
    if let Some(override_path) = std::env::var_os("CLASSROOM_DATA") {
        let root = PathBuf::from(override_path);
        let create = !root.join("database/classroom.db").is_file();
        return open(root, create);
    }
    start_configured(config, default)
}

fn start_configured(config: &Path, default: PathBuf) -> Result<Library> {
    let active = config.join("location.json");
    let pending = config.join("pending-location.json");
    let previous = config.join("previous-location.json");
    let configured = read_path(&active);
    let last_root = configured
        .as_ref()
        .ok()
        .and_then(|x| x.as_deref())
        .filter(|path| path.join("database/classroom.db").is_file())
        .or_else(|| {
            default
                .join("database/classroom.db")
                .is_file()
                .then_some(default.as_path())
        });

    // Tasks queued after confirmation belong to the current library. Resume
    // those jobs before activating the pending target on a later restart.
    if pending.is_file() {
        if let Some(root) = last_root {
            let read = Connection::open_with_flags(
                root.join("database/classroom.db"),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            );
            if let Ok(db) = read {
                let waiting = db.query_row("SELECT EXISTS(SELECT 1 FROM jobs)", [], |row| {
                    row.get::<_, bool>(0)
                });
                if matches!(waiting, Ok(true)) {
                    drop(db);
                    let mut library = open_existing(root.to_owned())?;
                    library.message = Some("原课堂库还有待处理任务，已推迟切换".into());
                    return Ok(library);
                }
            }
        }
    }
    let issue = match read_json(&pending) {
        Ok(Some(target)) => match (|| {
            let path = target["path"].as_str().ok_or("待切换路径无效")?;
            let initialize = target["initialize"].as_bool().ok_or("待切换类型无效")?;
            activate(config, PathBuf::from(path), initialize, last_root)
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
        Ok(Some(root)) => open_existing(root),
        Ok(None) if issue.is_none() => {
            let create = !default.join("database/classroom.db").exists();
            if create {
                open(default.clone(), true)
            } else {
                open_existing(default.clone())
            }
        }
        Ok(None) => open_existing(default.clone()),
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
                if let Ok(mut library) = open_existing(root) {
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

pub(super) fn recover(config: &Path, error: String) -> Result<Library> {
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
        match inspect(&folder) {
            Ok(LibraryKind::Existing) => match activate(config, folder, false, None) {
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
pub(super) fn inspect_data(path: PathBuf) -> Result<Value> {
    let kind = match inspect(&path)? {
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
    let kind = inspect(&path)?;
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
        classroom_storage::restore_library_backup(&source, &destination)?;
        Ok(Some(destination))
    })
    .await
    .map_err(err)?
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(inspect(&fixture.0).unwrap(), LibraryKind::Empty);
        assert!(!fixture.0.join("database").exists());
        fs::write(fixture.0.join("audio.wav"), b"fixture").unwrap();
        assert!(inspect(&fixture.0).is_err());
        assert!(!fixture.0.join("database").exists());
    }

    #[test]
    fn requested_existing_library_cannot_turn_into_a_new_library() {
        let fixture = Fixture::new();
        let config = fixture.0.join("config");
        let active = fixture.0.join("active");
        let candidate = fixture.0.join("candidate");
        fs::create_dir(&candidate).unwrap();
        drop(open(active.clone(), true).unwrap());
        write_path(&config.join("location.json"), &active).unwrap();
        assert!(activate(&config, candidate.clone(), false, Some(&active)).is_err());
        assert_eq!(
            read_path(&config.join("location.json")).unwrap(),
            Some(active.clone())
        );
        assert!(!candidate.join("database").exists());
        drop(activate(&config, candidate.clone(), true, Some(&active)).unwrap());
        assert_eq!(inspect(&candidate).unwrap(), LibraryKind::Existing);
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
        let library = open(active.clone(), true).unwrap();
        library
            .db
            .execute("INSERT INTO courses(name) VALUES ('AP Calculus')", [])
            .unwrap();
        drop(library);
        write_path(&config.join("location.json"), &active).unwrap();
        let pending = config.join("pending-location.json");
        write_json(&pending, &json!({"path": requested, "initialize": false})).unwrap();
        let reopened = start_configured(&config, default.clone()).unwrap();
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
        drop(open(previous.clone(), true).unwrap());
        write_path(&config.join("location.json"), &active).unwrap();
        write_path(&config.join("previous-location.json"), &previous).unwrap();
        let reopened = start_configured(&config, fixture.0.join("default")).unwrap();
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
        let library = open(active.clone(), true).unwrap();
        library
            .db
            .execute("INSERT INTO jobs(lesson) VALUES ('waiting')", [])
            .unwrap();
        drop(library);
        write_path(&config.join("location.json"), &active).unwrap();
        let pending = config.join("pending-location.json");
        write_json(&pending, &json!({"path": target, "initialize": true})).unwrap();

        let current = start_configured(&config, fixture.0.join("default")).unwrap();
        assert_eq!(current.root, active);
        assert!(pending.is_file());
        assert!(!target.join("database/classroom.db").exists());

        current.db.execute("DELETE FROM jobs", []).unwrap();
        drop(current);
        let next = start_configured(&config, fixture.0.join("default")).unwrap();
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
        drop(open(default.clone(), true).unwrap());

        let library = start_configured(&config, default.clone()).unwrap();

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
        let library = open(active.clone(), true).unwrap();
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

        let reopened = start_configured(&config, fixture.0.join("default")).unwrap();

        assert_eq!(reopened.root, active);
        assert!(reopened
            .message
            .as_deref()
            .is_none_or(|message| !message.contains("没有任何课堂记录")));
    }
}
