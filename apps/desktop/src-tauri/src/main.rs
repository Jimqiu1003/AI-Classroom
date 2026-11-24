#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use classroom_storage::{import_files, kind, load, save};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{fs, path::PathBuf, process::Command, sync::Mutex};
use tauri::{Manager, State};
use uuid::Uuid;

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
fn catalog(state: State<Store>) -> Result<Value> {
    let db = state.db.lock().map_err(err)?;
    let mut stmt = db
        .prepare("SELECT data FROM lessons ORDER BY rowid DESC")
        .map_err(err)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(err)?;
    let mut lessons = vec![];
    for row in rows {
        lessons.push(serde_json::from_str::<Value>(&row.map_err(err)?).map_err(err)?);
    }
    let mut courses = db
        .prepare("SELECT name FROM courses ORDER BY name COLLATE NOCASE")
        .map_err(err)?;
    let names = courses
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(json!({"root":state.root,"lessons":lessons,"courses":names}))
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
) -> Result<()> {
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
        );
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
    let Some(paths) = paths else { return Ok(()) };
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
}
#[tauri::command]
fn revise(state: State<Store>, id: String, key: String, value: String) -> Result<()> {
    let _guard = state.gpu.try_lock().map_err(|_| "请待处理结束后再修订")?;
    let db = state.db.lock().map_err(err)?;
    let mut item = load(&db, &id)?;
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
        if let Some(results) = item["results"].as_object_mut() {
            if let Some(old) = results.remove(&format!("{aid}/notes")) {
                item["history"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"key":format!("{aid}/notes"),"old":old}));
            }
        }
        item["summary"] = Value::Null;
        item["status"] = json!("阅读版已修订 · 可继续处理以更新相关笔记");
    }
    if key.contains("/note/") {
        item["summary"] = Value::Null;
        item["status"] = json!("笔记已修订 · 可更新整课速览");
    }
    item["edits"][key] = json!(value);
    save(&db, &item)
}
fn call_worker(app: &tauri::AppHandle, request: Value) -> Result<Value> {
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
#[tauri::command]
fn enqueue(state: State<Store>, id: String, route:Option<Value>, assets:Option<Vec<String>>) -> Result<()> {
    let db = state.db.lock().map_err(err)?;
    let mut current = load(&db, &id)?;
    if let Some(cfg)=&route {
        validate_route(cfg)?;
        let actual:Vec<_>=current["assets"].as_array().ok_or("资料无效")?.iter().filter_map(|a|a["id"].as_str()).collect();
        if assets.as_ref().is_none_or(|ids| *ids!=actual){return Err("资料已变更，请重新核对发送范围".into())}
    }
    if db
        .execute("INSERT OR IGNORE INTO jobs(lesson) VALUES(?1)", [&id])
        .map_err(err)?
        == 1
    {
        current["approved_assets"]=json!(assets);
        current["llm_route"]=json!(route);
        current["status"] = json!("已排队");
        save(&db, &current)?;
        state.queue.send(id).map_err(err)?;
    }
    Ok(())
}
async fn process_lesson(app: tauri::AppHandle, id: String) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        let _guard = state.gpu.lock().map_err(err)?;
        let initial = {
            let db = state.db.lock().map_err(err)?;
            load(&db, &id)?
        };
        if !initial["llm_route"].is_null() {
            let actual:Vec<_>=initial["assets"].as_array().ok_or("资料无效")?.iter().map(|a|&a["id"]).collect();
            if json!(actual)!=initial["approved_assets"]{return Err("资料已变更，请重新授权云端处理".into())}
        }
        for asset in initial["assets"].as_array().ok_or("缺少资料")? {
            let aid = asset["id"].as_str().unwrap();
            for stage in if asset["kind"] == "audio" {
                vec!["asr", "speakers", "verify", "cleanup", "notes"]
            } else {
                vec!["vision", "notes"]
            } {
                let key = format!("{aid}/{stage}");
                let lesson = {
                    let db = state.db.lock().map_err(err)?;
                    let mut current = load(&db, &id)?;
                    if !current["results"][&key].is_null() {
                        continue;
                    }
                    current["status"] = json!(format!("{} · {stage}", asset["name"]));
                    save(&db, &current)?;
                    current
                };
                let started=std::time::Instant::now();
                let result = call_worker(
                    &app,
                    json!({"stage":stage,"route":initial["llm_route"],"asset":asset,"lesson":lesson,"root":state.root}),
                );
                let db = state.db.lock().map_err(err)?;
                let mut current = load(&db, &id)?;
                match result {
                    Ok(mut data) => {
                        if stage=="notes" {
                           // Keep user-reviewed items visible even if a later model run phrases them differently.
                           if let Some(new)=data.as_array_mut(){
                              for rev in current["history"].as_array().into_iter().flatten().rev(){
                                 if rev["key"]!=key {continue}
                                 for n in rev["old"].as_array().into_iter().flatten(){
                                    let k=format!("{aid}/note/{}",json!([n["kind"],n["source"],n["text"]]));
                                    if (!current["edits"][&k].is_null() || !current["edits"][format!("{k}/status")].is_null()) && !new.contains(n){new.push(n.clone());}
                                 }
                                 break
                              }
                           }
                        }
                        current["runs"][&key]=json!({"duration_ms":started.elapsed().as_millis() as u64,"source_sha256":asset["sha256"],"worker_version":env!("CARGO_PKG_VERSION"),"asr":std::env::var("CLASSROOM_ASR").unwrap_or_else(|_|"qwen".into()),"llm":std::env::var("CLASSROOM_LLM").unwrap_or_else(|_|"qwen3.5:4b".into())});
                        if !initial["llm_route"].is_null() && matches!(stage,"notes"|"cleanup"|"vision"){current["runs"][&key]["llm"]=initial["llm_route"].clone();}
                        current["results"][&key] = data;
                        save(&db, &current)?
                    }
                    Err(e) => {
                        current["status"] = json!(format!("处理暂停 · {e}"));
                        save(&db, &current)?;
                        return Err(e);
                    }
                }
            }
        }
        let db = state.db.lock().map_err(err)?;
        let mut current = load(&db, &id)?;
        if current["summary"].is_null() && current["assets"] == initial["assets"] {
            current["status"] = json!("生成整课速览");
            save(&db, &current)?;
            drop(db);
            let output = call_worker(&app, json!({"stage":"summary","route":initial["llm_route"],"lesson":current}));
            let db = state.db.lock().map_err(err)?;
            let mut latest = load(&db, &id)?;
            match output {
                Ok(summary) if latest["assets"] == current["assets"] => {
                    latest["summary"] = summary;
                    latest["status"] = json!("完成")
                }
                Ok(_) => latest["status"] = json!("待处理"),
                Err(e) => {
                    latest["status"] = json!(format!("处理暂停 · {e}"));
                    save(&db, &latest)?;
                    return Err(e);
                }
            }
            return save(&db, &latest);
        }
        current["status"] = if current["assets"] == initial["assets"] {
            json!("完成")
        } else {
            json!("待处理")
        };
        save(&db, &current)
    })
    .await
    .map_err(err)?
}
#[tauri::command]
async fn tutor(
    app: tauri::AppHandle,
    question: String,
    context: String,
    cloud: bool,
    route:Option<Value>,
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
    if path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("models")) {
        if let Some(parent) = path.parent() {
            return parent.to_path_buf();
        }
    }
    path.to_path_buf()
}

#[tauri::command]
async fn choose_data(app: tauri::AppHandle) -> Result<Option<PathBuf>> {
    if let Some(folder) = rfd::AsyncFileDialog::new().pick_folder().await {
        let cfg = app.path().app_config_dir().map_err(err)?;
        fs::create_dir_all(&cfg).map_err(err)?;
        let selected = data_root_for_selection(folder.path());
        fs::write(
            cfg.join("location.json"),
            serde_json::to_vec(&selected).map_err(err)?,
        )
        .map_err(err)?;
        return Ok(Some(selected));
    }
    Ok(None)
}

#[tauri::command]
fn delete_lesson(state: State<Store>, id: String) -> Result<()> {
    let _guard = state.gpu.try_lock().map_err(|_| "请先等待处理完成")?;
    let db = state.db.lock().map_err(err)?;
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
        call_worker(&app, json!({"stage":"diagnostics","root":state.root,"cloud":cloud.unwrap_or(false)}))
    })
    .await
    .map_err(err)?
}
#[tauri::command]
async fn store_cloud_key(app: tauri::AppHandle, key: String,provider:Option<String>) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        call_worker(&app, json!({"stage":"credential","provider":provider.unwrap_or_else(||"OpenAI".into()),"key":key})).map(|_| ())
    })
    .await
    .map_err(err)?
}
#[tauri::command]
async fn cloud_key_status(app:tauri::AppHandle,provider:String)->Result<Value>{
    tauri::async_runtime::spawn_blocking(move||call_worker(&app,json!({"stage":"credential_status","provider":provider}))).await.map_err(err)?
}
#[tauri::command]
async fn check_go_usage(app:tauri::AppHandle,reuse_console:bool)->Result<Value>{
    tauri::async_runtime::spawn_blocking(move||call_worker(&app,json!({"stage":"go_usage","reuse_console":reuse_console}))).await.map_err(err)?
}
fn validate_route(cfg:&Value)->Result<()> {
    if !matches!(cfg["provider"].as_str(),Some("DeepSeek"|"OpenCode"|"OpenCode Go"|"OpenAI")) || cfg["model"].as_str().is_none_or(|s|s.trim().is_empty()||s.len()>200){return Err("云端服务或模型 ID 无效".into())}
    Ok(())
}
fn main() {
    tauri::Builder::default().plugin(tauri_plugin_single_instance::init(|app,_,_|{
        if let Some(w)=app.get_webview_window("main"){let _=w.show();let _=w.set_focus();}
    })).setup(|app|{
 let cfg=app.path().app_config_dir()?.join("location.json");
 let configured=if cfg.is_file(){Some(serde_json::from_slice::<PathBuf>(&fs::read(cfg)?)?)}else{None};
 let root=std::env::var_os("CLASSROOM_DATA").map(PathBuf::from).or(configured).unwrap_or(app.path().app_local_data_dir()?);
 let dir=root.join("database");fs::create_dir_all(&dir)?;
 let scope=app.asset_protocol_scope();
 scope.allow_directory(root.join("derived/visual-analysis"),true)?;
 scope.allow_directory(root.join("assets"),true)?;
 let db=Connection::open(dir.join("classroom.db"))?;
 db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE IF NOT EXISTS lessons(id TEXT PRIMARY KEY,data TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS courses(name TEXT PRIMARY KEY);
 CREATE TABLE IF NOT EXISTS jobs(lesson TEXT PRIMARY KEY);
 CREATE TABLE IF NOT EXISTS cloud_requests(sent_at TEXT DEFAULT CURRENT_TIMESTAMP, model TEXT,usage TEXT,text_chars INTEGER,images INTEGER);
 INSERT OR IGNORE INTO courses(name) SELECT DISTINCT json_extract(data,'$.course') FROM lessons;
 CREATE TRIGGER IF NOT EXISTS lesson_course AFTER INSERT ON lessons BEGIN INSERT OR IGNORE INTO courses VALUES(json_extract(NEW.data,'$.course')); END;")?;
 let (queue, pending)=std::sync::mpsc::channel::<String>();
 {let mut jobs=db.prepare("SELECT lesson FROM jobs ORDER BY rowid")?;
  for id in jobs.query_map([],|row|row.get::<_,String>(0))?{queue.send(id?)?;}
 }
 app.manage(Store{root,db:Mutex::new(db),gpu:Mutex::new(()),dropped:Mutex::new(vec![]),queue});
 let handle=app.handle().clone();
 std::thread::spawn(move||{
     for id in pending {
         let result=tauri::async_runtime::block_on(process_lesson(handle.clone(),id.clone()));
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
 }).invoke_handler(tauri::generate_handler![catalog,create_course,rename_lesson,revision,dropped_files,import_lesson,revise,enqueue,tutor,export_text,choose_data,delete_lesson,review_segment,diagnostics,store_cloud_key,cloud_key_status,check_go_usage]).run(tauri::generate_context!()).expect("无法启动课堂学习伴侣");
}
