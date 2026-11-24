use super::worker::call_worker;
use super::{err, validate_route, Result, Store};
use classroom_storage::{load, publish_notes, save};
use serde_json::{json, Value};
use tauri::{Manager, State};

#[tauri::command]
pub(super) fn enqueue(
    state: State<Store>,
    id: String,
    route: Option<Value>,
    assets: Option<Vec<String>>,
) -> Result<()> {
    let mut db = state.db.lock().map_err(err)?;
    let tx = db.transaction().map_err(err)?;
    let mut current = load(&tx, &id)?;
    if !current["archived_at"].is_null() {
        return Err("请先恢复已归档课堂".into());
    }

    if let Some(cfg) = &route {
        validate_route(cfg)?;
        let actual: Vec<_> = current["assets"]
            .as_array()
            .ok_or("资料无效")?
            .iter()
            .filter_map(|a| a["id"].as_str())
            .collect();
        if assets.as_ref().is_none_or(|ids| *ids != actual) {
            return Err("资料已变更，请重新核对发送范围".into());
        }
    }
    if tx
        .execute("INSERT OR IGNORE INTO jobs(lesson) VALUES(?1)", [&id])
        .map_err(err)?
        == 1
    {
        current["approved_assets"] = json!(assets);
        current["llm_route"] = json!(route);
        current["status"] = json!("已排队");
        current["active_step"] = Value::Null;
        save(&tx, &current)?;
        tx.commit().map_err(err)?;
        state.queue.send(id).map_err(err)?;
    }
    Ok(())
}
pub(super) async fn process_lesson(app: tauri::AppHandle, id: String) -> Result<()> {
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
        let assets = initial["assets"].as_array().ok_or("缺少资料")?;
        let total = assets.iter().map(|a| if a["kind"] == "audio" {5} else {2}).sum::<usize>() + 1;
        let mut step = 0;
        for asset in assets {
            let aid = asset["id"].as_str().unwrap();
            for stage in if asset["kind"] == "audio" {
                vec!["asr", "speakers", "verify", "cleanup", "notes"]
            } else {
                vec!["vision", "notes"]
            } {
                step += 1;
                let key = format!("{aid}/{stage}");
                let lesson = {
                    let db = state.db.lock().map_err(err)?;
                    let mut current = load(&db, &id)?;
                    if !current["results"][&key].is_null() {
                        continue;
                    }
                    let label = match stage {
                        "asr" => "转写与对齐",
                        "speakers" => "区分说话人",
                        "verify" => "复核转写",
                        "cleanup" => "整理转录",
                        "notes" => "生成笔记",
                        _ => "分析课件",
                    };
                    current["active_step"] = json!(key);
                    current["status"] = json!(format!("处理中 {step}/{total} · {label} · {}", asset["name"].as_str().unwrap_or("资料")));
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
                                    if ["", "/status", "/category", "/assignment/status"].iter()
                                        .any(|suffix| !current["edits"][format!("{k}{suffix}")].is_null())
                                        && !new.contains(n) { new.push(n.clone()); }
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
        if (current["summary"].is_null() || current["summary_dirty"] == true)
            && current["assets"] == initial["assets"]
        {
            current["active_step"] = json!("summary");
            current["status"] = json!(format!("处理中 {total}/{total} · 整理整课笔记"));
            save(&db, &current)?;
            drop(db);
            let output = call_worker(&app, json!({"stage":"summary","route":initial["llm_route"],"lesson":current}));
            let db = state.db.lock().map_err(err)?;
            let mut latest = load(&db, &id)?;
            match output {
                Ok(summary) if latest["assets"] == current["assets"] && latest["edits"] == current["edits"] => {
                    let timestamp = db.query_row("SELECT CURRENT_TIMESTAMP", [], |r| r.get(0)).map_err(err)?;
                    publish_notes(&mut latest, summary, timestamp);
                    latest["active_step"] = Value::Null;
                    latest["status"] = json!("完成")
                }
                Ok(_) => {
                    latest["active_step"] = Value::Null;
                    latest["status"] = json!("待处理");
                }
                Err(e) => {
                    latest["status"] = json!(format!("处理暂停 · {e}"));
                    save(&db, &latest)?;
                    return Err(e);
                }
            }
            return save(&db, &latest);
        }
        current["active_step"] = Value::Null;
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
