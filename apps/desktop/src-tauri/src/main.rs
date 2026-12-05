#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod recording;
mod candidate;
mod ipc;
mod job_control;
mod jobs;
mod library;
mod model_transfer;
mod models;
mod resource;
mod worker;

use classroom_storage::{
    begin_attempt, finish_attempt, import_files, load, record_user_decision, remove_lesson,
    request_fingerprint, restore_removed_lesson, save, unsettled_attempts, AttemptOutcome,
    CloudAdmission, CloudAttemptState, NewCloudRequest, Sources,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::Digest;
use std::{path::PathBuf, sync::Mutex};
use tauri::{Manager, State};

use worker::call_worker;

type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
/// Append a revision event even when a legacy or damaged lesson carries no history array.
/// Rebuilding the array is safer than panicking on a value the user cannot repair from the UI.
fn push_history(item: &mut Value, event: Value) {
    if item["history"].as_array_mut().is_none() {
        item["history"] = json!([]);
    }
    if let Some(history) = item["history"].as_array_mut() {
        history.push(event);
    }
}
struct Store {
    root: PathBuf,
    /// Shared by every classroom library, so switching libraries never costs
    /// another full set of weights.
    models: PathBuf,
    model_message: Option<String>,
    db: Mutex<Connection>,
    gpu: Mutex<()>,
    cpu: Mutex<()>,
    running_jobs: Mutex<std::collections::BTreeMap<String, std::sync::Arc<job_control::JobControl>>>,
    resources: Mutex<resource::ResourceManager>,
    model_jobs: Mutex<std::collections::BTreeMap<String, std::sync::Arc<std::sync::atomic::AtomicBool>>>,
    dropped: Mutex<Vec<PathBuf>>,
    queue: std::sync::mpsc::Sender<String>,
    audio_progress: Mutex<std::collections::BTreeMap<String, Value>>,
    storage_message: Option<String>,
    /// 原生录音。录音文件先落 `<root>/recording-staging/`，停止后由前端触发导入。
    recording: recording::RecordingManager,
    /// 录音中关窗口的"已经拦过一次"标记。
    ///
    /// 第一次关闭被拦下并通知前端；如果前端没接住（页面崩溃、正停在别的页面且
    /// 监听没挂上），第二次必须放行——窗口关不掉比丢一条录音更糟，而 `.partial`
    /// 文件下次启动还能从恢复流程里救回来。
    recording_close_guard: std::sync::Arc<std::sync::atomic::AtomicBool>,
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
        .prepare("SELECT data, EXISTS(SELECT 1 FROM jobs WHERE lesson = lessons.id), COALESCE((SELECT priority FROM job_queue_order WHERE lesson = lessons.id), 1) FROM lessons ORDER BY rowid DESC")
        .map_err(err)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, u8>(2)?)))
        .map_err(err)?;
    let mut lessons = vec![];
    for row in rows {
        let (raw, queued, priority) = row.map_err(err)?;
        let mut lesson: Value = serde_json::from_str(&raw).map_err(err)?;
        lesson["queued"] = json!(queued);
        lesson["job_priority"] = json!(priority);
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
        json!({"root":state.root,"model_store":json!({"root":state.models,"message":state.model_message}),"lessons":lessons,"courses":names,"version":env!("CARGO_PKG_VERSION"),"storage":library::status(&app, &state.storage_message)}),
    )
}
#[tauri::command]
fn processing_audio(state: State<Store>, id: Option<String>) -> Result<Option<Value>> {
    let progress = state.audio_progress.lock().map_err(err)?;
    Ok(match id {
        Some(id) => progress.get(&id).cloned(),
        None => progress.values().next_back().cloned(),
    })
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
    reference: Option<bool>,
) -> Result<Option<String>> {
    if course.trim().is_empty() || title.trim().is_empty() {
        return Err("请填写课程与标题".into());
    }
    // 默认走硬链接：同卷零拷贝，且删掉原文件后库内副本仍在。
    // 跨卷时 `import_files` 会自动回退为复制。
    let sources = if reference.unwrap_or(false) { Sources::Reference } else { Sources::Link };
    let dropped = { std::mem::take(&mut *state.dropped.lock().map_err(err)?) };
    if !dropped.is_empty() {
        return import_files(
            &state.root,
            &mut *state.db.lock().map_err(err)?,
            id,
            course,
            title,
            date,
            sources(dropped),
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
        &mut *state.db.lock().map_err(err)?,
        id,
        course,
        title,
        date,
        sources(paths),
    )
    .map(Some)
}
#[tauri::command]
fn revise(state: State<Store>, id: String, key: String, value: String) -> Result<()> {
    let _guard = state.gpu.try_lock().map_err(|_| "请待处理结束后再修订")?;
    let db = state.db.lock().map_err(err)?;
    if db.query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE lesson=?1)", [&id], |row| row.get::<_, bool>(0)).map_err(err)? {
        return Err("请待处理结束后再修订".into());
    }
    let mut item = load(&db, &id)?;
    let previous = item["edits"][&key].clone();
    push_history(&mut item, json!({"key":key,"old":previous,"new":value}));
    if let Some((aid, _)) = key
        .split_once("/row/")
        .filter(|(_, index)| index.parse::<usize>().is_ok())
        .or_else(|| key.split_once("/SPEAKER_"))
        .or_else(|| key.split_once("/speaker-row/"))
    {
        classroom_storage::mark_notes_dirty(&mut item);
        if let Some(results) = item["results"].as_object_mut() {
            if let Some(old) = results.remove(&format!("{aid}/notes")) {
                push_history(&mut item, json!({"key":format!("{aid}/notes"),"old":old}));
            }
        }
        item["status"] = json!("阅读版已修订 · 可继续处理以更新相关笔记");
    }
    if key.contains("/note/") {
        classroom_storage::mark_notes_dirty(&mut item);
        item["status"] = json!("笔记已修订 · 可更新整课笔记");
    }
    item["edits"][key] = json!(value);
    save(&db, &item)
}
#[tauri::command]
fn save_manual_notes(state: State<Store>, id: String, text: String) -> Result<()> {
    classroom_storage::save_manual_notes(&*state.db.lock().map_err(err)?, &id, &text)
}

#[tauri::command]
fn save_manual_segment(
    state: State<Store>,
    id: String,
    asset: String,
    segment: Option<String>,
    start: f64,
    text: String,
) -> Result<()> {
    classroom_storage::save_manual_segment(
        &*state.db.lock().map_err(err)?,
        &id,
        &asset,
        segment.as_deref(),
        start,
        &text,
    )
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
        check_cloud_route(cloud, &route)?;
        let _guard = if cloud {
            None
        } else {
            Some(state.gpu.try_lock().map_err(|_| "GPU 正在处理课堂")?)
        };
        // Named before the image block moves `attachment`: otherwise the ledger
        // loses the only link between this question and a lesson.
        let (lesson_id, asset_id) = match attachment.as_ref() {
            Some((id, aid, _)) => (Some(id.clone()), Some(aid.clone())),
            None => (None, None),
        };
        let image=if let Some((id,aid,index))=attachment{
           let db=state.db.lock().map_err(err)?;let lesson=load(&db,&id)?;
           let page=lesson["results"][format!("{aid}/vision")][index]["preview"].as_str().ok_or("页面预览不可用")?;
           let file=PathBuf::from(page).canonicalize().map_err(err)?;
           if !file.starts_with(state.root.join("derived/visual-analysis").canonicalize().map_err(err)?){return Err("预览路径无效".into())}
           Some(file)
        }else{None};
        if !cloud {
            return call_worker(&app,json!({"stage":"tutor","question":question,"context":context,"cloud":cloud,"route":route,"image":image}));
        }
        tutor_in_cloud(&app, &state, question, context, route, image, lesson_id, asset_id)
    })
    .await
    .map_err(err)?
}

/// Send one ticketed cloud request. The ticket is written and committed before
/// the request exists, so a crash between here and the provider leaves a record
/// that the request may have been billed.
fn tutor_in_cloud(
    app: &tauri::AppHandle,
    state: &Store,
    question: String,
    context: String,
    route: Option<Value>,
    image: Option<PathBuf>,
    lesson_id: Option<String>,
    asset_id: Option<String>,
) -> Result<Value> {
    let route = route.ok_or("云端处理需要先选择服务与模型")?;
    let provider = route["provider"]
        .as_str()
        .ok_or("云端处理需要先选择服务与模型")?
        .to_owned();
    let model = route["model"]
        .as_str()
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let image_hash = match image.as_deref() {
        Some(path) => Some(file_sha256(path)?),
        None => None,
    };
    let fingerprint = request_fingerprint(
        "tutor",
        &provider,
        &model,
        &context,
        &question,
        image_hash.as_deref(),
    );

    // A tutor question is scoped to a lesson only when a page was attached, so
    // the ledger names one only then.
    // The gate lives in the ledger, not here: the pipeline sends through the same
    // function, so the tutor and the stages cannot drift into two different sets
    // of rules for when money may be spent twice.
    let (attempt_id, attempt_no) = {
        let mut db = state.db.lock().map_err(err)?;
        match begin_attempt(
            &mut db,
            &NewCloudRequest {
                stage: "tutor",
                provider: &provider,
                model: &model,
                fingerprint: &fingerprint,
                text_chars: (context.chars().count() + question.chars().count()) as i64,
                images: image.is_some(),
                lesson_id: lesson_id.as_deref(),
                asset_id: asset_id.as_deref(),
                // A tutor question sends text and maybe one page, never an asset.
                source_sha: None,
            },
        )? {
            // In flight, unprovable, or already billed: sending again would buy a
            // second answer for a question that may already have one.
            CloudAdmission::Blocked { reason, previous } => {
                return Ok(json!({
                    "status": "unsettled",
                    "reason": reason,
                    "message": reason.message(),
                    "attempt": previous,
                }))
            }
            CloudAdmission::Allowed(admission) => (admission.attempt_id, admission.attempt_no),
        }
    };

    let mut worker = worker::Worker::new(app);
    let reply = worker.call_with_attempt(
        json!({"stage":"tutor","question":question,"context":context,"cloud":true,"route":route,"image":image}),
        Some(&attempt_id),
    );

    let outcome = match &reply {
        Ok(reply) => AttemptOutcome {
            state: CloudAttemptState::Succeeded,
            model: reply["model"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| Some(model.clone())),
            usage_json: reply.get("usage").map(Value::to_string),
            error_class: None,
            error_http: None,
        },
        Err(failure) => AttemptOutcome {
            state: failure.class.terminal_state(),
            model: None,
            usage_json: None,
            error_class: Some(failure.class),
            error_http: failure.http,
        },
    };
    // A short retry covers a lock held by a concurrent reader. Without a record
    // the attempt stays pending and the next start settles it as unknown, which
    // is the honest answer; resending to "fix the bookkeeping" is not.
    let recorded = settle_attempt(state, &attempt_id, &outcome).is_ok();

    match reply {
        Ok(reply) => Ok(json!({
            "status": "succeeded",
            "answer": reply["answer"].clone(),
            "attempt_id": attempt_id,
            "attempt_no": attempt_no,
            "recorded": recorded,
        })),
        Err(failure) => {
            let message = String::from(worker::WorkerFailure {
                class: failure.class,
                http: failure.http,
                message: failure.message,
            });
            Err(message)
        },
    }
}

fn settle_attempt(state: &Store, attempt_id: &str, outcome: &AttemptOutcome) -> Result<()> {
    let mut last = String::new();
    for _ in 0..3 {
        match state.db.lock() {
            Ok(db) => match finish_attempt(&db, attempt_id, outcome) {
                Ok(()) => return Ok(()),
                Err(error) => last = error,
            },
            Err(error) => last = err(error),
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    Err(last)
}

fn file_sha256(path: &std::path::Path) -> Result<String> {
    let bytes = std::fs::read(path).map_err(err)?;
    Ok(format!("{:x}", sha2::Sha256::digest(&bytes)))
}

/// Full-text search across every lesson's notes and transcripts.
///
/// The strategy is part of the answer, not an implementation detail: a one- or
/// two-character query is answered by a substring scan because the trigram index
/// cannot express it, and the UI says so rather than implying the index always
/// answered.
#[tauri::command]
fn search_lessons(state: State<Store>, query: String, limit: Option<usize>) -> Result<Value> {
    let db = state.db.lock().map_err(err)?;
    serde_json::to_value(classroom_storage::search(
        &db,
        &query,
        limit.unwrap_or(50),
    )?)
    .map_err(err)
}

/// Read-only diagnosis of one lesson, for the user and for a bug report.
///
/// It writes nothing and carries no lesson text, so it is safe to run on a lesson
/// that is mid-processing and safe to paste into an issue. See
/// `classroom_storage::diagnose` for what it includes and what it refuses to.
#[tauri::command]
fn lesson_diagnostics(state: State<Store>, id: String) -> Result<Value> {
    let db = state.db.lock().map_err(err)?;
    let mut report = classroom_storage::diagnose_lesson(&db, &id)?;
    report["artifact_files"] = classroom_storage::unindexed_artifacts(&db, &state.root, 200)?;
    Ok(report)
}

/// Read-only view of the cloud attempts that still need a decision. Without it
/// an `unknown` attempt is invisible, which makes the whole state machine a
/// private record nobody can act on.
#[tauri::command]
fn cloud_attempts(state: State<Store>) -> Result<Value> {
    let db = state.db.lock().map_err(err)?;
    serde_json::to_value(unsettled_attempts(&db)?).map_err(err)
}
/// Settle an attempt by user decision. Two decisions exist, and the ledger
/// refuses everything else: claiming success would invent an answer nobody
/// received, and a retry is a new attempt that points back with `retry_of`.
///
/// * `abandoned` — the outcome of an `unknown` attempt is unprovable and the user
///   chose not to retry.
/// * `acknowledged` — the provider billed an unusable answer and the user has been
///   told a resend costs again.
#[tauri::command]
fn abandon_attempt(
    state: State<Store>,
    attempt_id: String,
    decision: Option<String>,
) -> Result<()> {
    let db = state.db.lock().map_err(err)?;
    let decision = match decision.as_deref() {
        // The original command only ever abandoned, so the default keeps every
        // existing caller working.
        None | Some("abandoned") => CloudAttemptState::Abandoned,
        Some("acknowledged") => CloudAttemptState::Acknowledged,
        Some(other) => return Err(format!("未知的云端请求决定：{other}")),
    };
    record_user_decision(&db, &attempt_id, decision)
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
        classroom_storage::verify_external_source(asset)?;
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
    Ok(rfd::AsyncFileDialog::new()
        .pick_folder()
        .await
        .map(|folder| data_root_for_selection(folder.path())))
}
#[tauri::command]
fn delete_lesson(state: State<Store>, id: String) -> Result<()> {
    let _guard = state.gpu.try_lock().map_err(|_| "请先等待处理完成")?;
    let mut db = state.db.lock().map_err(err)?;
    remove_lesson(&mut db, &id)
}

#[tauri::command]
async fn prepare_external_sources(app: tauri::AppHandle, id: String) -> Result<Value> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        let lesson = load(&*state.db.lock().map_err(err)?, &id)?;
        let mut outcomes = serde_json::Map::new();
        for asset in lesson["assets"].as_array().into_iter().flatten() {
            if let (true, Some(id)) = (asset["storage"] == "external", asset["id"].as_str()) {
                let result = classroom_storage::verify_external_source(asset).and_then(|path| {
                    if let Some(path) = path {
                        app.asset_protocol_scope().allow_file(path).map_err(err)?;
                    }
                    Ok(())
                });
                outcomes.insert(id.to_owned(), json!(result.err()));
            }
        }
        Ok(Value::Object(outcomes))
    })
    .await
    .map_err(err)?
}

#[tauri::command]
fn restore_lesson(state: State<Store>, id: String) -> Result<()> {
    let mut db = state.db.lock().map_err(err)?;
    restore_removed_lesson(&mut db, &id)
}

#[tauri::command]
fn removed_lessons(state: State<Store>) -> Result<Vec<Value>> {
    let db = state.db.lock().map_err(err)?;
    let mut query = db.prepare(
        "SELECT id, json_extract(data, '$.title'), removed_at
         FROM removed_lessons ORDER BY removed_at DESC, rowid DESC",
    ).map_err(err)?;
    let rows = query.query_map([], |row| {
        let id: String = row.get(0)?;
        let title: Option<String> = row.get(1)?;
        let removed_at: String = row.get(2)?;
        Ok(json!({"id": id, "title": title, "removed_at": removed_at}))
    }).map_err(err)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(err)
}

#[tauri::command]
async fn diagnostics(app: tauri::AppHandle, cloud: Option<bool>, profile: Option<String>) -> Result<Value> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();
        let profile = profile.filter(|profile| !profile.is_empty()).unwrap_or_else(jobs::selected_profile);
        if !matches!(profile.as_str(), "qwen" | "whisper" | "starter" | "cloud") {
            return Err("课堂处理配置无效".into());
        }
        worker::Worker::new(&app).with_profile(profile).call(
            json!({"stage":"diagnostics","root":state.root,"cloud":cloud.unwrap_or(false)})
        ).map_err(String::from)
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
#[tauri::command]
async fn speech_connection(app: tauri::AppHandle, request: Value) -> Result<Value> {
    let credentials = app.path().app_local_data_dir().map_err(err)?.join("credentials");
    tauri::async_runtime::spawn_blocking(move || {
        call_worker(&app, json!({
            "stage": "speech_connection", "credentials": credentials, "request": request,
        }))
    })
    .await
    .map_err(err)?
}
fn validate_route(cfg: &Value) -> Result<()> {
    if cfg["provider"] == "DashScope" {
        let allowed = |value: &Value| value.as_str().is_some_and(|id| (1..=63).contains(&id.len())
            && id.as_bytes()[0].is_ascii_alphanumeric()
            && id.as_bytes()[id.len() - 1].is_ascii_alphanumeric()
            && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'));
        if cfg["model"] != "qwen3.6-plus"
            || !matches!(cfg["region"].as_str(), Some("cn-beijing" | "ap-southeast-1"))
            || !allowed(&cfg["workspace"])
            || !allowed(&cfg["connection"])
            || cfg["asr_model"] != "qwen-audio-3.1-asr-flash-filetrans"
        {
            return Err("请在设置中选择有效的百炼课堂连接".into());
        }
        return Ok(());
    }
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
/// A cloud request must name its provider and model. Falling back to a default
/// provider would send classroom material somewhere the user never approved.
fn check_cloud_route(cloud: bool, route: &Option<Value>) -> Result<()> {
    if cloud {
        let cfg = route.as_ref().ok_or("云端处理需要先选择服务与模型")?;
        validate_route(cfg)?;
    }
    Ok(())
}
fn main() {
    let mut arguments = std::env::args_os().skip(1);
    let candidate_mode = arguments.next();
    let candidate_mode = candidate_mode.as_deref().and_then(std::ffi::OsStr::to_str);
    if let Some(mode @ ("--candidate-health-check" | "--candidate-check-library" | "--candidate-check-idle-library")) = candidate_mode {
        let schema = arguments.next().and_then(|arg| arg.to_str()?.parse::<u32>().ok());
        let result = match (schema, arguments.next(), arguments.next()) {
            (Some(schema), Some(database), None) if mode != "--candidate-health-check" =>
                candidate::check_library(std::path::Path::new(&database), schema, mode == "--candidate-check-idle-library"),
            (Some(schema), Some(snapshot), None) =>
                candidate::health_check(std::path::Path::new(&snapshot), schema),
            _ => Err(format!("Usage: {mode} <schema-version> <database-file>")),
        };
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    match candidate::launch_registered_install() {
        Ok(true) => return,
        Ok(false) => {},
        Err(message) => {
            rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Error)
                .set_title("无法启动课堂学习伴侣")
                .set_description(message)
                .show();
            std::process::exit(1);
        }
    }
    tauri::Builder::default().plugin(tauri_plugin_single_instance::init(|app,_,_|{
        if let Some(w)=app.get_webview_window("main"){let _=w.show();let _=w.set_focus();}
    })).setup(|app|{
 let cfg=app.path().app_config_dir()?;
 let data_root=app.path().app_local_data_dir()?;
 let library=library::start(&cfg,data_root.clone(),data_root)
     .or_else(|error| if std::env::var_os("CLASSROOM_DATA").is_some() {
         Err(error)
     } else {
         library::recover(&cfg, &app.path().app_local_data_dir().map_err(|e| e.to_string())?, error)
     }).map_err(std::io::Error::other)?;
 let library::Library {root,db,message}=library;
 // 优先读取用户选定的模型库，否则跟随当前账户的应用数据目录。
 let model_default=app.path().app_local_data_dir()?.join("models");
 let model_shared=classroom_storage::model_root(&db,&model_default);
 let (models,model_message)=if classroom_storage::setting(&db,"storage.models.explicit").as_deref()==Some("true") {
     (model_shared,None)
 } else {
     models::resolve(model_shared,&root)
 };
 if let Some(note)=&model_message{eprintln!("模型库：{note}");}
 // 库内有模型而共享位置为空：把库内 `models` **真正所在**的位置登记成共享根。
 //
 // 旧模型库可能通过 junction 指向其他磁盘。记录其真实位置即可复用已有文件。
 // 登记它，下次 `resolve` 直接命中共享分支，库内那个 junction 变成可有可无。
 //
 // 只在两个条件同时成立时写：`resolve` 走了回退（说明共享位置是空的），
 // 且回退值确实落在库内。其余情况不动配置。
 if model_message.is_some() && models.starts_with(&root) {
     if let Some(real)=models::dereference(&models){
         if real!=model_default&&classroom_storage::set_setting(&db,"storage.models.root",&real.to_string_lossy()).is_ok(){
             eprintln!("模型库已登记为共享根：{}（未复制任何文件）",real.display());
         }
     }
 }
 let mut db = db;
 // 数据迁移：结构已经到当前版本，但 `lessons.data` 里那些内容还没进关系表。
 //
 // 判断依据是 `legacy_json`——它是 Phase 4 填的，为 NULL 就说明这节课没迁。
 // 没有这一步，升级后的库看起来正常（`load` 会回退读 `data`），但 FTS 搜索、
 // 孤儿回收、按库导出子集全都没有数据可用。
 //
 // 同步做而不是扔到后台：迁移中途的库两条读路径会给出不同结果，用户这时点开
 // 一节课应当看到确定的答案。代价是首次启动慢一些（要移动素材文件），这是
 // 一次性成本。
 {
     let pending: i64 = db
         .query_row("SELECT count(*) FROM lessons WHERE legacy_json IS NULL", [], |row| row.get(0))
         .unwrap_or(0);
     if pending > 0 {
         eprintln!("发现 {} 节未迁移的课堂，开始把数据搬进关系表…", pending);
         match classroom_storage::migrate_library(&mut db, &root, "课堂库", false) {
             Ok(report) => {
                 eprintln!(
                     "数据迁移完成：课堂 {} / 素材 {} / 对象 {} / 笔记 {} / 转录段 {} / 说话人段 {}",
                     report.lessons_expanded, report.assets_created, report.objects_created,
                     report.notes_migrated, report.transcript_segments, report.speaker_segments
                 );
                 for warning in &report.warnings {
                     eprintln!("  注意：{warning}");
                 }
             }
             // 迁移失败不回滚结构迁移：库仍然是可打开的（读 `data` 那条路还在），
             // 只是新能力用不上。把原因说清楚，不要静默。
             Err(error) => eprintln!("数据迁移失败，课堂仍可读取但新功能不可用：{error}"),
         }
     }
 }

 let scope=app.asset_protocol_scope();
 scope.allow_directory(root.join("derived/visual-analysis"),true)?;
 // 资料现在按内容寻址存放在 objects/ 下；assets/ 保留给旧库里的历史课堂。
 scope.allow_directory(root.join("objects"),true)?;
 scope.allow_directory(root.join("assets"),true)?;
 let (queue, pending)=std::sync::mpsc::channel::<String>();
 let resumed = {
    let mut jobs=db.prepare("SELECT lesson FROM jobs ORDER BY rowid")?;
    let rows=jobs.query_map([],|row|row.get::<_,String>(0))?;
    rows.collect::<std::result::Result<Vec<_>,_>>()?
 };
 for id in resumed {
    if let Ok(mut lesson)=load(&db,&id) {
        if jobs::was_stopped(&lesson) {
            db.execute("DELETE FROM jobs WHERE lesson=?1", [&id])?;
            continue;
        }
        lesson["status"]=json!("等待恢复");
        lesson["active_step"]=Value::Null;
        save(&db,&lesson)?;
    }
    queue.send(id)?;
 }
 // The desktop is a single instance, so no request of ours can still be in
 // flight here: every remaining pending row belongs to a process that is gone.
 if let Err(error) = classroom_storage::converge_stale_attempts(&mut db, 0) {
     eprintln!("云端请求记录收敛失败：{error}");
 }
  // Same reasoning for local stages: a `running` execution record is one a dead
  // process left behind, and leaving it `running` makes every later report lie
  // about what is actually happening.
  match classroom_storage::converge_stale_executions(&db) {
      Ok(0) => {}
      Ok(count) => eprintln!("{count} 条阶段执行记录被中断，已标记为未知"),
      Err(error) => eprintln!("阶段执行记录收敛失败：{error}"),
  }
  // Lessons that claim to be processing while nothing is queued for them are
  // residue from a process that died mid-stage: the status write failed and the
  // queue row was deleted anyway, so nothing would ever look at them again.
  // They are marked, not resumed — re-running a stage is the user's decision.
  // This runs after `converge_stale_attempts`, so a stage that was waiting on a
  // provider is already `unknown` and the gate will refuse to send it again.
  match jobs::interrupted_lessons(&mut db) {
      Ok(stranded) if !stranded.is_empty() => {
          eprintln!(
              "发现 {} 节被中断的课堂，已标记为可继续：{}",
              stranded.len(),
              stranded.join("、")
          );
      }
      Ok(_) => {}
      Err(error) => eprintln!("中断课堂扫描失败：{error}"),
  }
  // The artifact registry: files were always published and never indexed, so a
  // library upgraded from an earlier build has a `derived/artifacts/` directory
  // full of files that nothing can account for. Registering them is idempotent and
  // only uses ownership the lesson record already states.
  match classroom_storage::backfill_artifacts(&db) {
      Ok(0) => {}
      Ok(count) => eprintln!("课堂产物索引已补齐：{count} 条"),
      Err(error) => eprintln!("课堂产物索引补齐失败：{error}"),
  }
  let recording_root=root.clone();
  let close_guard=std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
 app.manage(Store{recording:recording::RecordingManager::new(recording_root),recording_close_guard:close_guard.clone(),root,models,model_message,db:Mutex::new(db),gpu:Mutex::new(()),cpu:Mutex::new(()),running_jobs:Mutex::default(),resources:Mutex::default(),model_jobs:Mutex::default(),dropped:Mutex::new(vec![]),queue,audio_progress:Mutex::new(std::collections::BTreeMap::new()),storage_message:message}); jobs::start_dispatcher(app.handle().clone(), pending);
  // 录音状态推送：任何页面都能收到，不必等录音面板轮询。
  recording::monitor::spawn(app.handle().clone(),close_guard);
  // 上次没导入的录音只通知一次；具体内容由前端调 `recording_recoverable` 取。
  let stranded=app.state::<Store>().recording.scan_recoverable().len();
  recording::monitor::recovery_available(app.handle(),stranded);
 Ok(())
 }).on_window_event(|window,event|{
     if let tauri::WindowEvent::CloseRequested{api,..}=event{
        let store=window.state::<Store>();
        // 只有录音真的在进行时才拦。停在结果卡上不算——那时音频已经 finalize 过，
        // 关窗口不会丢任何东西。
        let status=store.recording.status();
        let guard=store.recording_close_guard.clone();
        if status.state.is_active()&&!guard.swap(true,std::sync::atomic::Ordering::Relaxed){
           api.prevent_close();
           recording::monitor::close_blocked(&window.app_handle().clone(),&status);
        }
     }
     if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop{paths,..})=event{
        let store=window.state::<Store>();
        if let Ok(mut pending)=store.dropped.lock(){*pending=paths.clone();};
     }
 }).invoke_handler(tauri::generate_handler![catalog,archive_lesson,processing_audio,create_course,rename_lesson,revision,dropped_files,import_lesson,revise,jobs::preview_cloud_lesson,jobs::enqueue,jobs::set_job_priority,jobs::stop_job,resource::resource_status,resource::optimize_resources,models::choose_model_store,models::inspect_model_manifest,models::preview_models_migration,models::migrate_models,models::model_identities,models::measure_model_identity,models::download_model,models::pause_model_download,models::resume_model_download,models::discard_model_download,models::activate_model,models::model_jobs,models::catalog::model_setup,models::catalog::install_model_setup,models::catalog::enable_model_setup,models::catalog::save_model_download_token,models::catalog::local_ollama_status,models::catalog::pull_local_ollama_model,save_manual_notes,save_manual_segment,tutor,cloud_attempts,abandon_attempt,export_text,choose_data,library::inspect_data,library::stage_data,library::cancel_data_switch,library::backup_data,library::restore_data,delete_lesson,restore_lesson,removed_lessons,prepare_external_sources,review_segment,diagnostics,store_cloud_key,cloud_key_status,check_go_usage,speech_connection,lesson_diagnostics,search_lessons,recording::commands::list_recording_devices,recording::commands::recording_permission_status,recording::commands::recording_status,recording::commands::recording_waveform,recording::commands::recording_start,recording::commands::recording_stop,recording::commands::recording_recoverable,recording::commands::recording_recover,recording::commands::recording_discard,recording::commands::recording_import]).run(tauri::generate_context!()).expect("无法启动课堂学习伴侣");
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_rebuilt_when_a_lesson_carries_no_array() {
        for damaged in [json!(null), json!("text"), json!({"0": "object"})] {
            let mut lesson = json!({"id": "l", "history": damaged});
            push_history(
                &mut lesson,
                json!({"key": "audio/row/1", "old": null, "new": "fix"}),
            );
            let history = lesson["history"]
                .as_array()
                .expect("history must become an array");
            assert_eq!(history.len(), 1);
            assert_eq!(history[0]["key"], "audio/row/1");
        }
    }

    #[test]
    fn history_keeps_earlier_events_in_order() {
        let mut lesson = json!({"history": [{"key": "first"}]});
        push_history(&mut lesson, json!({"key": "second"}));
        let history = lesson["history"].as_array().unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0]["key"], "first");
        assert_eq!(history[1]["key"], "second");
    }

    #[test]
    fn cloud_requests_must_name_a_provider_and_model() {
        assert!(check_cloud_route(true, &None).is_err());
        assert!(
            check_cloud_route(true, &Some(json!({"provider": "OpenAI", "model": "  "}))).is_err()
        );
        assert!(check_cloud_route(
            true,
            &Some(json!({"provider": "Somewhere Else", "model": "gpt-4.1-mini"}))
        )
        .is_err());
        assert!(check_cloud_route(
            true,
            &Some(json!({"provider": "OpenAI", "model": "gpt-4.1-mini"}))
        )
        .is_ok());
    }
}
