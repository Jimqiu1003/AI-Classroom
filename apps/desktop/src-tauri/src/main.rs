#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod jobs;
mod library;
mod worker;

use classroom_storage::{import_files, kind, load, mark_notes_dirty, save};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{fs, path::PathBuf, sync::Mutex};
use tauri::{Manager, State};
use uuid::Uuid;
use worker::call_worker;

type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
struct Store {
    root: PathBuf,
    db: Mutex<Connection>,
    gpu: Mutex<()>,
    dropped: Mutex<Vec<PathBuf>>,
    queue: std::sync::mpsc::Sender<String>,
    audio_progress: Mutex<Option<Value>>,
    storage_message: Option<String>,
}
#[tauri::command]
fn dropped_files(state: State<Store>) -> Result<Vec<String>> {
    Ok(state
        .dropped
        .lock()
        .map_err(err)?
        .iter()
        .map(|p| {
            p.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        })
        .collect())
}
#[tauri::command]
fn catalog(app: tauri::AppHandle, state: State<Store>) -> Result<Value> {
    let db = state.db.lock().map_err(err)?;
    let mut stmt = db
        .prepare("SELECT data, EXISTS(SELECT 1 FROM jobs WHERE lesson = lessons.id) FROM lessons ORDER BY rowid DESC")
        .map_err(err)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))
        .map_err(err)?;
    let mut lessons = vec![];
    for row in rows {
        let (raw, queued) = row.map_err(err)?;
        let mut lesson: Value = serde_json::from_str(&raw).map_err(err)?;
        lesson["queued"] = json!(queued);
        lessons.push(lesson);
    }
    let mut courses = db
        .prepare("SELECT name FROM courses ORDER BY name COLLATE NOCASE")
        .map_err(err)?;
    let names = courses
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(
        json!({"root":state.root,"lessons":lessons,"courses":names,"version":env!("CARGO_PKG_VERSION"),
            "storage": library::status(&app, &state.storage_message)}),
    )
}
#[tauri::command]
fn processing_audio(state: State<Store>) -> Result<Option<Value>> {
    Ok(state.audio_progress.lock().map_err(err)?.clone())
}

#[tauri::command]
fn notes_progress(state: State<Store>, id: String, asset: String) -> Result<Vec<Value>> {
    use std::io::{Read, Seek, SeekFrom};
    let id = uuid::Uuid::parse_str(&id).map_err(err)?;
    let asset = uuid::Uuid::parse_str(&asset).map_err(err)?;
    let path = state.root.join("logs").join(format!("notes-{id}-{asset}.jsonl"));
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(err(e)),
    };
    let end = file.metadata().map_err(err)?.len();
    file.seek(SeekFrom::Start(end.saturating_sub(8192))).map_err(err)?;
    let mut bytes = Vec::new();
    file.take(8192).read_to_end(&mut bytes).map_err(err)?;
    let mut entries: Vec<Value> = bytes.split(|byte| *byte == b'\n').rev()
        .filter_map(|line| serde_json::from_slice(line).ok()).take(12).collect();
    entries.reverse();
    Ok(entries)
}

#[tauri::command]
fn archive_lesson(state: State<Store>, id: String, archive: bool) -> Result<()> {
    let db = state.db.lock().map_err(err)?;
    let queued: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE lesson = ?1)",
            [&id],
            |r| r.get(0),
        )
        .map_err(err)?;
    if queued {
        return Err("课堂正在排队或处理，结束后可以归档".into());
    }
    let mut lesson = load(&db, &id)?;
    if archive {
        if lesson["archived_at"].is_null() {
            let timestamp: String = db
                .query_row("SELECT CURRENT_TIMESTAMP", [], |r| r.get(0))
                .map_err(err)?;
            lesson["archived_at"] = json!(timestamp);
        }
    } else {
        lesson["archived_at"] = Value::Null;
    }
    save(&db, &lesson)
}

#[tauri::command]
fn create_course(state: State<Store>, name: String) -> Result<()> {
    if name.trim().is_empty() {
        return Err("请输入课程名".into());
    }
    state
        .db
        .lock()
        .map_err(err)?
        .execute(
            "INSERT OR IGNORE INTO courses(name) VALUES(?1)",
            [name.trim()],
        )
        .map_err(err)?;
    Ok(())
}
#[tauri::command]
fn rename_lesson(state: State<Store>, id: String, title: String) -> Result<()> {
    if title.trim().is_empty() {
        return Err("课堂标题不能为空".into());
    }
    let db = state.db.lock().map_err(err)?;
    let mut lesson = load(&db, &id)?;
    lesson["title"] = json!(title.trim());
    save(&db, &lesson)
}
#[tauri::command]
fn revision(state: State<Store>) -> Result<u64> {
    Ok(state.db.lock().map_err(err)?.total_changes())
}
#[tauri::command]
async fn import_lesson(
    state: State<'_, Store>,
    id: Option<String>,
    course: String,
    title: String,
    date: String,
) -> Result<Option<String>> {
    if course.trim().is_empty() || title.trim().is_empty() {
        return Err("请填写课程与标题".into());
    }
    let dropped = { std::mem::take(&mut *state.dropped.lock().map_err(err)?) };
    if !dropped.is_empty() {
        return import_files(
            &state.root,
            &*state.db.lock().map_err(err)?,
            id,
            course,
            title,
            date,
            dropped,
        )
        .map(Some);
    }
    let paths = rfd::AsyncFileDialog::new()
        .add_filter(
            "课堂资料",
            &[
                "wav", "mp3", "m4a", "pdf", "pptx", "jpg", "jpeg", "png", "heic",
            ],
        )
        .pick_files()
        .await;
    let Some(paths) = paths else { return Ok(None) };
    let paths = paths.into_iter().map(|p| p.path().to_owned()).collect();
    import_files(
        &state.root,
        &*state.db.lock().map_err(err)?,
        id,
        course,
        title,
        date,
        paths,
    )
    .map(Some)
}
#[tauri::command]
fn revise(state: State<Store>, id: String, key: String, value: String) -> Result<()> {
    let _guard = state.gpu.try_lock().map_err(|_| "请待处理结束后再修订")?;
    let db = state.db.lock().map_err(err)?;
    let mut item = load(&db, &id)?;
    apply_revision(&mut item, &key, &value);
    save(&db, &item)
}

fn apply_revision(item: &mut Value, key: &str, value: &str) {
    let previous = item["edits"][&key].clone();
    item["history"]
        .as_array_mut()
        .unwrap()
        .push(json!({"key":key,"old":previous,"new":value}));
    if let Some((aid, _)) = key
        .split_once("/row/")
        .filter(|(_, index)| index.parse::<usize>().is_ok())
        .or_else(|| key.split_once("/SPEAKER_"))
        .or_else(|| key.split_once("/speaker-row/"))
    {
        mark_notes_dirty(item);
        if let Some(results) = item["results"].as_object_mut() {
            if let Some(old) = results.remove(&format!("{aid}/notes")) {
                item["history"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"key":format!("{aid}/notes"),"old":old}));
            }
        }
        item["status"] = json!("阅读版已修订 · 可继续处理以更新相关笔记");
    }
    if key.contains("/note/") && !key.ends_with("/status") && !key.ends_with("/category") {
        mark_notes_dirty(item);
        item["status"] = json!("笔记已修订 · 可更新整课笔记");
    }
    item["edits"][key] = json!(value);
}

#[cfg(test)]
mod revision_tests {
    use super::*;

    #[test]
    fn assignment_status_does_not_replace_notes() {
        let published = json!([{"text":"Power rule", "sources":["audio/0"]}]);
        let mut lesson = json!({"summary":published,"edits":{},"history":[]});
        let key = r#"audio/note/["task",0,"Finish exercises"]/assignment/status"#;
        apply_revision(&mut lesson, key, "已完成");
        assert_eq!(lesson["summary"], published);
        assert_eq!(lesson["edits"][key], "已完成");
        assert!(lesson["summary_dirty"].is_null());
    }

    #[test]
    fn transcript_revision_preserves_published_version_and_raw_source() {
        let published = json!([{"text":"Power rule", "sources":["audio/0"]}]);
        let raw = json!([{"text":"Read chapter 3","start":4}]);
        let notes = json!([{"text":"Read chapter 3","kind":"task","source":0}]);
        let mut lesson = json!({"assets":[{"id":"audio"}], "summary":published,
            "results":{"audio/asr":raw,"audio/notes":notes},"edits":{},"history":[]});
        apply_revision(&mut lesson, "audio/row/0", "Read chapter 2");
        assert_eq!(lesson["summary"], published);
        assert_eq!(lesson["summary_dirty"], true);
        assert_eq!(lesson["results"]["audio/asr"], raw);
        assert_eq!(lesson["summary_sources"]["audio"], notes);
        assert_eq!(lesson["history"][1]["old"], notes);
        assert!(lesson["results"]["audio/notes"].is_null());
    }
}
#[tauri::command]
async fn tutor(
    app: tauri::AppHandle,
    question: String,
    context: String,
    cloud: bool,
    route: Option<Value>,
    attachment: Option<(String, String, usize)>,
) -> Result<Value> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        if cloud {if let Some(cfg)=&route{validate_route(cfg)?;}}
        let _guard = if cloud {
            None
        } else {
            Some(state.gpu.try_lock().map_err(|_| "GPU 正在处理课堂")?)
        };
        let image=if let Some((id,aid,index))=attachment{
           let db=state.db.lock().map_err(err)?;let lesson=load(&db,&id)?;
           let page=lesson["results"][format!("{aid}/vision")][index]["preview"].as_str().ok_or("页面预览不可用")?;
           let file=PathBuf::from(page).canonicalize().map_err(err)?;
           if !file.starts_with(state.root.join("derived/visual-analysis").canonicalize().map_err(err)?){return Err("预览路径无效".into())}
           Some(file)
        }else{None};
        let reply=call_worker(&app,json!({"stage":"tutor","question":question,"context":context,"cloud":cloud,"route":route,"image":image}))?;
        if cloud{
          let db=state.db.lock().map_err(err)?;
          db.execute("INSERT INTO cloud_requests(model,usage,text_chars,images) VALUES(?1,?2,?3,?4)",
              rusqlite::params![reply["model"].as_str(),reply["usage"].to_string(),(context.chars().count()+question.chars().count()) as u64,image.is_some()]).map_err(err)?;
          Ok(reply["answer"].clone())
        }else{Ok(reply)}
    })
    .await
    .map_err(err)?
}
#[tauri::command]
async fn export_text(text: String) -> Result<()> {
    if let Some(file) = rfd::AsyncFileDialog::new()
        .set_file_name("课堂笔记.md")
        .save_file()
        .await
    {
        file.write(text.as_bytes()).await.map_err(err)?;
    }
    Ok(())
}
#[tauri::command]
async fn review_segment(
    app: tauri::AppHandle,
    id: String,
    aid: String,
    index: usize,
) -> Result<String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        let _guard = state.gpu.try_lock().map_err(|_| "另一个任务正在处理")?;
        let lesson = {
            let db = state.db.lock().map_err(err)?;
            load(&db, &id)?
        };
        let asset = lesson["assets"]
            .as_array()
            .and_then(|a| a.iter().find(|a| a["id"] == aid && a["kind"] == "audio"))
            .ok_or("未知录音")?;
        let segment = lesson["results"][format!("{aid}/asr")]
            .get(index)
            .ok_or("未知片段")?;
        let value = call_worker(
            &app,
            json!({"stage":"review","asset":asset,"segment":segment,"root":state.root}),
        )?;
        value
            .as_str()
            .map(String::from)
            .ok_or("复核结果无效".into())
    })
    .await
    .map_err(err)?
}
fn data_root_for_selection(path: &std::path::Path) -> PathBuf {
    if path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("models"))
    {
        if let Some(parent) = path.parent() {
            return parent.to_path_buf();
        }
    }
    path.to_path_buf()
}

#[tauri::command]
async fn choose_data() -> Result<Option<PathBuf>> {
    if let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await {
        return Ok(Some(data_root_for_selection(folder.path())));
    }
    Ok(None)
}

#[tauri::command]
fn delete_lesson(state: State<Store>, id: String) -> Result<()> {
    let _guard = state.gpu.try_lock().map_err(|_| "请先等待处理完成")?;
    let db = state.db.lock().map_err(err)?;
    if db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE lesson=?1)",
            [&id],
            |r| r.get::<_, bool>(0),
        )
        .map_err(err)?
    {
        return Err("课堂正在处理或排队".into());
    }
    let lesson = load(&db, &id)?;
    Uuid::parse_str(&id).map_err(err)?;
    // Keep the database record until all owned copies have been removed. A retry is safe.
    for a in lesson["assets"].as_array().ok_or("缺少资料")? {
        let p = PathBuf::from(a["path"].as_str().ok_or("缺少文件路径")?);
        if !p.exists() {
            continue;
        }
        let canonical = p.canonicalize().map_err(err)?;
        let category = kind(&p).ok_or("文件类型错误")?;
        let owned = state
            .root
            .join("assets")
            .join(category)
            .join(&id)
            .canonicalize()
            .map_err(err)?;
        if canonical.parent() != Some(owned.as_path())
            || p.file_stem().and_then(|s| s.to_str()) != a["id"].as_str()
        {
            return Err("资料路径校验失败".into());
        }
        fs::remove_file(canonical).map_err(err)?;
    }
    let previews = state.root.join("derived/visual-analysis").join(&id);
    if previews.is_dir() {
        let parent = state
            .root
            .join("derived/visual-analysis")
            .canonicalize()
            .map_err(err)?;
        let resolved = previews.canonicalize().map_err(err)?;
        if resolved.parent() != Some(parent.as_path()) {
            return Err("预览目录校验失败".into());
        }
        fs::remove_dir_all(resolved).map_err(err)?;
    }
    db.execute("DELETE FROM lessons WHERE id=?1", [id])
        .map_err(err)?;
    Ok(())
}
#[tauri::command]
async fn diagnostics(app: tauri::AppHandle, cloud: Option<bool>) -> Result<Value> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        call_worker(
            &app,
            json!({"stage":"diagnostics","root":state.root,"cloud":cloud.unwrap_or(false)}),
        )
    })
    .await
    .map_err(err)?
}
#[tauri::command]
async fn store_cloud_key(
    app: tauri::AppHandle,
    key: String,
    provider: Option<String>,
) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        call_worker(&app, json!({"stage":"credential","provider":provider.unwrap_or_else(||"OpenAI".into()),"key":key})).map(|_| ())
    })
    .await
    .map_err(err)?
}
#[tauri::command]
async fn cloud_key_status(app: tauri::AppHandle, provider: String) -> Result<Value> {
    tauri::async_runtime::spawn_blocking(move || {
        call_worker(
            &app,
            json!({"stage":"credential_status","provider":provider}),
        )
    })
    .await
    .map_err(err)?
}
#[tauri::command]
async fn check_go_usage(app: tauri::AppHandle, reuse_console: bool) -> Result<Value> {
    tauri::async_runtime::spawn_blocking(move || {
        call_worker(
            &app,
            json!({"stage":"go_usage","reuse_console":reuse_console}),
        )
    })
    .await
    .map_err(err)?
}
fn validate_route(cfg: &Value) -> Result<()> {
    if !matches!(
        cfg["provider"].as_str(),
        Some("DeepSeek" | "OpenCode" | "OpenCode Go" | "OpenAI")
    ) || cfg["model"]
        .as_str()
        .is_none_or(|s| s.trim().is_empty() || s.len() > 200)
    {
        return Err("云端服务或模型 ID 无效".into());
    }
    Ok(())
}
fn main() {
    tauri::Builder::default().plugin(tauri_plugin_single_instance::init(|app,_,_|{
        if let Some(w)=app.get_webview_window("main"){let _=w.show();let _=w.set_focus();}
    })).setup(|app|{
 let cfg=app.path().app_config_dir()?;
 let library=library::start(&cfg,app.path().app_local_data_dir()?)
    .or_else(|error| if std::env::var_os("CLASSROOM_DATA").is_some() {
        Err(error)
    } else {
        library::recover(&cfg,error)
    }).map_err(std::io::Error::other)?;
 let library::Library {root,db,message}=library;
 let scope=app.asset_protocol_scope();
 scope.allow_directory(root.join("derived/visual-analysis"),true)?;
 scope.allow_directory(root.join("assets"),true)?;
 let (queue, pending)=std::sync::mpsc::channel::<String>();
 let resumed = {
    let mut jobs=db.prepare("SELECT lesson FROM jobs ORDER BY rowid")?;
    let rows=jobs.query_map([],|row|row.get::<_,String>(0))?;
    rows.collect::<std::result::Result<Vec<_>,_>>()?
 };
 for id in resumed {
    if let Ok(mut lesson)=load(&db,&id) {
        lesson["status"]=json!("等待恢复");
        lesson["active_step"]=Value::Null;
        save(&db,&lesson)?;
    }
    queue.send(id)?;
 }
 app.manage(Store{root,db:Mutex::new(db),gpu:Mutex::new(()),dropped:Mutex::new(vec![]),queue,audio_progress:Mutex::new(None),storage_message:message});
 let handle=app.handle().clone();
 std::thread::spawn(move||{
     for id in pending {
         let result=tauri::async_runtime::block_on(jobs::process_lesson(handle.clone(),id.clone()));
         let state=handle.state::<Store>();
         if let Ok(db)=state.db.lock(){
             if let Err(e)=result{if let Ok(mut lesson)=load(&db,&id){lesson["status"]=json!(format!("处理暂停 · {e}"));let _=save(&db,&lesson);}}
             let _=db.execute("DELETE FROM jobs WHERE lesson=?1",[&id]);
         };
     }
 });Ok(())
 }).on_window_event(|window,event|{
     if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop{paths,..})=event{
        let store=window.state::<Store>();
        if let Ok(mut pending)=store.dropped.lock(){*pending=paths.clone();};
     }
 }).invoke_handler(tauri::generate_handler![catalog,archive_lesson,processing_audio,notes_progress,create_course,rename_lesson,revision,dropped_files,import_lesson,revise,jobs::enqueue,tutor,export_text,choose_data,library::inspect_data,library::stage_data,library::cancel_data_switch,delete_lesson,review_segment,diagnostics,store_cloud_key,cloud_key_status,check_go_usage]).run(tauri::generate_context!()).expect("无法启动课堂学习伴侣");
}
