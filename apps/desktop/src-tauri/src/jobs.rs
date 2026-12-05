use super::worker::{Worker, WorkerFailure};
use super::{err, job_control::JobControl, settle_attempt, validate_route, Result, Store};
use classroom_storage::{
    begin_attempt, fingerprint_reuses, load, read_fingerprint, request_fingerprint,
    runs_on_provider, save, write_fingerprint, AttemptOutcome, CloudAdmission, CloudAttemptState,
    CloudPlan, FingerprintInputs, FingerprintModel, FingerprintPrompt, FingerprintWorker,
    NewCloudRequest, Stage, StageFingerprint, Workflow,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::{Manager, State};

#[tauri::command]
pub(super) fn preview_cloud_lesson(
    state: State<Store>,
    id: String,
    route: Value,
    profile: Option<String>,
) -> Result<Value> {
    let db = state.db.lock().map_err(err)?;
    let lesson = load(&db, &id)?;
    let profile = profile.unwrap_or_else(selected_profile);
    let plan = plan_cloud_lesson(&lesson, &profile, &route)?;
    let names: Vec<_> = lesson["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|asset| &asset["name"])
        .collect();
    Ok(json!({
        "approval": plan.approval(),
        "title": lesson["title"],
        "course": lesson["course"],
        "assets": names,
        "uploadsAudio": profile == "cloud" && lesson["assets"].as_array()
            .is_some_and(|assets| assets.iter().any(|asset| asset["kind"] == "audio")),
    }))
}

fn plan_cloud_lesson(lesson: &Value, profile: &str, route: &Value) -> Result<CloudPlan> {
    validate_route(route)?;
    match profile {
        "qwen" | "whisper" => {}
        "cloud" if route["provider"] == "DashScope" => {}
        "cloud" => return Err("完全云端处理需要百炼语音与整理连接".into()),
        "starter" => return Err("Starter 只运行本地音频转录，请选择 Full 再授权云端处理".into()),
        _ => return Err("未知处理配置".into()),
    }
    if route["provider"] == "DashScope" {
        return CloudPlan::for_lesson(lesson, profile, &json!({
            "provider": route["provider"], "model": route["model"], "connection": route["connection"],
            "region": route["region"], "workspace": route["workspace"], "asr_model": route["asr_model"],
        }));
    }
    let protocol = match route["protocol"].as_str() {
        Some(value @ ("responses" | "chat-completions")) => Some(value),
        None if route["protocol"].is_null() => None,
        _ => return Err("云端协议无效".into()),
    };
    // Retain only fields the existing BYOK adapter consumes.
    let route = json!({
        "provider": route["provider"], "model": route["model"],
        "protocol": protocol, "reuse_console": route["reuse_console"] == true,
    });
    CloudPlan::for_lesson(lesson, profile, &route)
}

#[tauri::command]
pub(super) fn enqueue(
    state: State<Store>,
    id: String,
    route: Option<Value>,
    approval: Option<String>,
    priority: Option<u8>,
    profile: Option<String>,
) -> Result<()> {
    let mut db = state.db.lock().map_err(err)?;
    let tx = db.transaction().map_err(err)?;
    let mut current = load(&tx, &id)?;
    if !current["archived_at"].is_null() {
        return Err("请先恢复已归档课堂".into());
    }

    let profile = profile.unwrap_or_else(selected_profile);
    if !matches!(profile.as_str(), "starter" | "whisper" | "qwen" | "cloud") {
        return Err("未知处理配置".into());
    }
    if profile == "cloud" && route.is_none() {
        return Err("请在设置中配置百炼连接并授权云端处理".into());
    }
    let plan = if let Some(route) = route {
        let plan = plan_cloud_lesson(&current, &profile, &route)?;
        if approval.as_deref() != Some(plan.approval()) {
            return Err("发送范围或云端设置已变更，请重新授权云端处理".into());
        }
        Some(plan)
    } else {
        None
    };

    if tx
        .execute("INSERT OR IGNORE INTO jobs(lesson) VALUES(?1)", [&id])
        .map_err(err)?
        == 1
    {
        classroom_storage::rank_job(&tx, &id, priority.unwrap_or(1))?;
        let mut workflow = retry_workflow(&current, &profile, plan.is_none())?;
        // Keep the legacy fields readable by 2.3 and storage diagnostics.
        current["approved_assets"] = if plan.is_some() {
            let ids: Vec<_> = current["assets"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|asset| &asset["id"])
                .collect();
            json!(ids)
        } else {
            Value::Null
        };
        current["llm_route"] = plan.as_ref().map_or(Value::Null, |plan| plan.route().clone());
        workflow.cloud_plan = plan;
        current["status"] = json!("已排队");
        current["active_step"] = Value::Null;

        write_workflow(&mut current, &workflow)?;
        classroom_storage::write_lesson(&tx, &current)?;
        tx.commit().map_err(err)?;
        state.queue.send(id).map_err(err)?;
    }
    Ok(())
}
#[tauri::command]
pub(super) fn set_job_priority(state: State<Store>, id: String, priority: u8) -> Result<()> {
    let db = state.db.lock().map_err(err)?;
    let lesson = load(&db, &id)?;
    if lesson["active_step"].is_string() {
        return Err("只能调整等待中的任务".into());
    }
    classroom_storage::rank_job(&db, &id, priority)
}

#[tauri::command]
pub(super) fn stop_job(state: State<Store>, id: String) -> Result<()> {
    let mut db = state.db.lock().map_err(err)?;
    if let Some(control) = state.running_jobs.lock().map_err(err)?.get(&id) {
        let mut lesson = load(&db, &id)?;
        if lesson["status"] != "完成" {
            control.stop()?;
            mark_stopped(&mut lesson);
            save(&db, &lesson)?;
        }
        return Ok(());
    }
    let tx = db.transaction().map_err(err)?;
    if tx
        .execute("DELETE FROM jobs WHERE lesson=?1", [&id])
        .map_err(err)?
        != 0
    {
        let mut lesson = load(&tx, &id)?;
        mark_stopped(&mut lesson);
        classroom_storage::write_lesson(&tx, &lesson)?;
    }
    tx.commit().map_err(err)
}

fn mark_stopped(lesson: &mut Value) {
    lesson["status"] = json!("处理暂停 · 已终止");
    lesson["active_step"] = Value::Null;
}

pub(super) fn was_stopped(lesson: &Value) -> bool {
    matches!(
        lesson["status"].as_str(),
        Some("处理暂停 · 已终止" | "已终止")
    )
}

async fn process_lesson(app: tauri::AppHandle, id: String, control: Arc<JobControl>) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Store>();

        let initial = load(&*state.db.lock().map_err(err)?, &id)?;
        let mut workflow = if initial["workflow_run"].is_null() {
            Workflow::for_lesson(&initial, &selected_profile())?
        } else {
            serde_json::from_value(initial["workflow_run"].clone()).map_err(err)?
        };
        workflow.check_input(&initial)?;
        let resource = if workflow.profile == "starter" { &state.cpu } else { &state.gpu };
        let plan = workflow.cloud_plan.clone();
        if let Some(plan) = &plan {
            validate_route(plan.route())?;
            plan.check(&initial, &workflow.profile)?;
        } else if !initial["llm_route"].is_null() {
            return Err("旧云端任务需要重新核对发送范围并授权".into());
        }
        let cloud = plan.is_some();
        workflow.recover(cloud)?;
        if workflow.profile == "cloud" && initial["assets"].as_array()
            .is_some_and(|assets| assets.iter().any(|asset| asset["kind"] != "audio"))
        {
            // Check document preprocessing before initiating any paid audio requests.
            let prerequisites = Worker::for_profile(&app, "cloud".into(), Arc::clone(&control))
                .call(json!({"stage":"cloud_document_readiness", "assets":initial["assets"]}))?;
            if prerequisites != true {
                return Err("课件预处理未就绪".into());
            }
        }
        for asset in initial["assets"].as_array().into_iter().flatten() {
            classroom_storage::verify_external_source(asset)?;
        }

        // Read once per run, not per stage: measuring identities is a deliberate
        // action, this only reads what it recorded. A library that was never
        // measured yields an empty map, and every fingerprint is built without a
        // digest exactly as it was before — no silent claim of tracking.
        let identities: std::collections::BTreeMap<_, _> = {
            let db = state.db.lock().map_err(err)?;
            classroom_storage::load_model_identities(&db)
                .unwrap_or_default()
                .into_iter()
                .map(|identity| (identity.id.clone(), identity))
                .collect()
        };
        let meta = RunMeta::new(
            &workflow.profile,
            plan.as_ref().map(|plan| plan.route().clone()),
            prompt_digest(&app),
            identities,
        );
        let mut worker = Worker::for_profile(&app, workflow.profile.clone(), Arc::clone(&control));
        while let Some(stage) = workflow.next_ready()?.cloned() {
            control.check()?;
            // The lane is claimed further down, once the checkpoint question is
            // settled: begin_stage owns the decision so there is exactly one place
            // that can take it. Claiming here as well deadlocks the loop, because
            // a std Mutex is not reentrant.
            let step = workflow.completed.len() + 1;
            workflow.start(&stage.key)?;
            let asset = stage.asset.as_deref().and_then(|id| {
                initial["assets"]
                    .as_array()?
                    .iter()
                    .find(|asset| asset["id"] == id)
            });
            if stage.asset.is_some() && asset.is_none() {
                return Err("找不到处理阶段对应的课堂资料".into());
            }
            // Read the lesson and decide whether a recorded checkpoint covers this
            // stage. Nothing in here touches the inference lane.
            let (lesson, stage_fingerprint, checkpoint) = {
                let db = state.db.lock().map_err(err)?;
                control.check()?;
                let mut lesson = load(&db, &id)?;
                workflow.check_input(&lesson)?;
                let stage_fingerprint = meta.fingerprint(&lesson, &stage);
                let checkpoint =
                    reusable_checkpoint(&state.root, &lesson, &stage, &stage_fingerprint);
                if checkpoint.is_none() {
                    lesson["active_step"] = json!(stage.key);
                    lesson["status"] = json!(format!(
                        "处理中 {step}/{} · {}",
                        workflow.nodes.len(),
                        stage_label(&stage.operation)
                    ));
                    // Commit the marker before asking the worker to do anything.
                    write_workflow(&mut lesson, &workflow)?;
                    save(&db, &lesson)?;
                }
                (lesson, stage_fingerprint, checkpoint)
            };


            // A reused checkpoint runs nothing, so it must not hold the lane.
            let cloud_audio = workflow.profile == "cloud" && stage.operation == "asr";
            let stage_plan = plan.as_ref().filter(|_| runs_on_provider(&stage.operation) || cloud_audio);
            let mut stage_route = stage_plan.map_or(Value::Null, |plan| plan.route().clone());
            if cloud_audio {
                stage_route["model"] = stage_route["asr_model"].clone();
            }
            let lane = match begin_stage(resource, checkpoint, !cloud_audio && holds_lane(&stage.operation, cloud))? {
                StageWork::Reused(artifact) => {
                    let db = state.db.lock().map_err(err)?;
                    control.check()?;
                    let mut latest = load(&db, &id)?;
                    workflow.check_input(&latest)?;
                    workflow.finish(&stage.key, artifact)?;
                    write_workflow(&mut latest, &workflow)?;
                    save(&db, &latest)?;
                    continue;
                }
                StageWork::Running(lane) => lane,
            };

            // Record the cloud request before it exists, so a crash between here
            // and the provider still leaves evidence that it may be billed.
            let attempt = if let Some(plan) = stage_plan {
                if stage.operation == "vision" || cloud_audio {
                    if let Some(asset) = asset {
                        classroom_storage::verify_external_source(asset)?;
                    }
                }
                let mut db = state.db.lock().map_err(err)?;
                control.check()?;
                let latest = load(&db, &id)?;
                plan.check(&latest, &workflow.profile)?;
                plan.check(&lesson, &workflow.profile)?;
                let charge = cloud_charge(true, &stage_route, &lesson, &stage, &stage_fingerprint)
                    .ok_or("云端处理缺少有效路由")?;
                Some(begin_stage_attempt(&mut db, &charge)?)
            } else {
                None
            };
            // A stage that runs on this machine buys nothing, but it still has to
            // leave a record: issue #22 could only be diagnosed by noticing that
            // `cleanup` had no attempt at all. A cloud stage already wrote its row
            // in the same transaction as the bill, under the same id.
            let execution = if attempt.is_some() {
                None
            } else {
                let db = state.db.lock().map_err(err)?;
                let sha = asset.and_then(|asset| asset["sha256"].as_str());
                classroom_storage::begin_local_execution(
                    &db,
                    &id,
                    stage.asset.as_deref(),
                    &stage.operation,
                    sha,
                    None,
                )?
            };

            let started = std::time::Instant::now();
            let reply = {
                // Holding the lane means inference: the reuse path already left.
                let _lane = lane;
                worker.call_with_attempt(
                    json!({
                        "stage":stage.operation, "route":stage_route, "asset":asset, "run_id":workflow.id(),
                        "lesson":lesson, "root":state.root,
                    }),
                    attempt.as_ref().map(|attempt| attempt.id.as_str()),
                )
            };
            // Settle before the failure propagates: the record is the only thing
            // a later retry can be judged against. If settling itself fails the row
            // stays pending, and startup converges it to `unknown` — resending a
            // request to tidy the bookkeeping is exactly how money is spent twice.
            if let Some(attempt) = &attempt {
                let outcome = stage_outcome(&reply, &attempt.model);
                let _ = settle_attempt(&state, &attempt.id, &outcome);
            } else if let Some(execution) = &execution {
                let (state_name, error_class) = match &reply {
                    Ok(_) => ("succeeded", None),
                    Err(failure) => (failure.class.terminal_state().as_str(), Some(failure.class.as_str())),
                };
                if let Ok(db) = state.db.lock() {
                    if let Err(error) =
                        classroom_storage::finish_execution(&db, execution, state_name, error_class)
                    {
                        // The row stays `running`; startup converges it to
                        // `unknown`, which is the honest reading.
                        eprintln!("阶段执行记录未能结算：{error}");
                    }
                }
            }
            let mut output = reply.map_err(String::from)?;
            // The worker can be replaced on its own, so the record names the
            // build it reported rather than the one that shipped the desktop.
            let worker_version = worker.worker_version().to_owned();
            let db = state.db.lock().map_err(err)?;
            control.check()?;
            let mut latest = load(&db, &id)?;
            workflow.check_input(&latest)?;
            if latest["edits"] != lesson["edits"] {
                return Err("课堂修订已变化，请重新处理".into());
            }
            let hash = if let Some(asset) = asset {
                let aid = stage.asset.as_deref().ok_or("课堂资料缺少 ID")?;
                if cloud_audio {
                    let speakers = output["speakers"].take();
                    if !speakers.is_array() || !output["rows"].is_array() {
                        return Err("百炼输出缺少有效转录结果".into());
                    }
                    let speaker_key = format!("{aid}/speakers");
                    let speaker_hash = classroom_storage::publish_artifact(&state.root, &speakers)?;
                    latest["results"][&speaker_key] = speakers;
                    latest["artifacts"][&speaker_key] = json!(speaker_hash);
                    output = output["rows"].take();
                }
                if stage.operation == "notes" {
                    keep_reviewed_notes(&mut latest, &stage.key, aid, &mut output);
                }
                let artifact = portable_artifact(&state.root, &stage.operation, &output)?;
                let hash = classroom_storage::publish_artifact(&state.root, &artifact)?;
                latest["runs"][&stage.key] = run_metadata(
                    &worker_version,
                    started.elapsed().as_millis() as u64,
                    &asset["sha256"],
                    &workflow.profile,
                    json!(std::env::var("CLASSROOM_LLM").unwrap_or_else(|_| "qwen3.5:4b".into())),
                );
                if stage_plan.is_some() {
                    latest["runs"][&stage.key]["llm"] = stage_route.clone();
                }
                latest["artifacts"][&stage.key] = json!(hash);
                latest["results"][&stage.key] = output;
                Some(hash)
            } else {
                let timestamp = db
                    .query_row("SELECT CURRENT_TIMESTAMP", [], |row| row.get(0))
                    .map_err(err)?;
                classroom_storage::publish_notes(&state.root, &mut latest, output, timestamp)?;
                latest["summary_artifact"].as_str().map(str::to_owned)
            };
            // Recorded only once the stage actually produced a result, so an
            // interrupted stage never looks verified.
            let fingerprint = meta.fingerprint(&latest, &stage);
            write_fingerprint(&mut latest, &stage.key, &fingerprint)?;
            workflow.finish(&stage.key, hash)?;
            write_workflow(&mut latest, &workflow)?;
            // The file is on disk; now index it. A failure here is logged and not
            // fatal: the file is already published and `backfill_artifacts` repairs
            // the registry at startup. Failing the stage would throw away work the
            // user already paid for.
            match classroom_storage::register_lesson_artifacts(&db, &latest) {
                Ok(_) => {}
                Err(error) => eprintln!("课堂产物未登记，启动时会补：{error}"),
            }
            save(&db, &latest)?;
        }

        let db = state.db.lock().map_err(err)?;
        control.check()?;
        let mut current = load(&db, &id)?;
        workflow.check_input(&current)?;
        current["active_step"] = Value::Null;
        current["status"] = json!("完成");
        write_workflow(&mut current, &workflow)?;
        save(&db, &current)
    })
    .await
    .map_err(err)?
}

/// Take the processing lane for one stage, or nothing when the stage does not
/// need it.
///
/// The lane is a plain `Mutex`, so a returned guard must live for the whole
/// stage body: taking and dropping it around parts of a stage would let two
/// local models run at once.
fn hold_lane(lane: &Mutex<()>, hold: bool) -> Result<Option<MutexGuard<'_, ()>>> {
    if hold {
        Ok(Some(lane.lock().map_err(err)?))
    } else {
        Ok(None)
    }
}
/// One run record: what produced this artifact, and for how long.
///
/// `worker_version` is the build the worker itself reported. The desktop's own
/// version says nothing about who computed the notes, because the worker can be
/// replaced without touching the desktop.
fn run_metadata(
    worker_version: &str,
    duration_ms: u64,
    source_sha256: &Value,
    profile: &str,
    llm: Value,
) -> Value {
    json!({
        "duration_ms": duration_ms,
        "source_sha256": source_sha256,
        "worker_version": worker_version,
        "asr": profile,
        "llm": llm,
    })
}

/// What one stage needs before it can proceed.
enum StageWork<'a> {
    /// A recorded artifact already covers this stage: nothing runs.
    Reused(Option<String>),
    /// The stage runs. The lane is held only when a local model actually runs;
    /// a provider-answered stage carries `None` so another job may use it.
    Running(Option<std::sync::MutexGuard<'a, ()>>),
}

/// Claim the model lane only when the stage will actually run. Holding the lane
/// therefore always means inference is happening, which the reuse path used to
/// break by taking it before looking at the checkpoint.
fn begin_stage<'a>(
    lane: &'a std::sync::Mutex<()>,
    checkpoint: Option<Option<String>>,
    holds: bool,
) -> Result<StageWork<'a>> {
    match checkpoint {
        Some(artifact) => Ok(StageWork::Reused(artifact)),
        None => Ok(StageWork::Running(hold_lane(lane, holds)?)),
    }
}

/// Whether a stage needs the lane before it runs.
///
/// A provider-answered stage uploads text or pages and then waits on a network
/// reply; the machine runs no model, so another job may hold the lane meanwhile.
/// Everything else keeps exclusive use, exactly as before.
fn holds_lane(operation: &str, cloud: bool) -> bool {
    !(cloud && runs_on_provider(operation))
}

/// A stage that is about to spend money at a provider, described the way the
/// ledger needs it.
struct CloudCharge {
    stage: String,
    provider: String,
    model: String,
    fingerprint: String,
    text_chars: i64,
    images: bool,
    /// The lesson and asset the money is spent on, so the ledger row can answer
    /// "which lesson is stuck, and what did it cost" later.
    lesson_id: String,
    asset_id: Option<String>,
    /// Content hash of the asset the stage reads, for the execution record.
    source_sha: Option<String>,
}

/// Only a lesson with a cloud route pays a provider, and only `notes`, `cleanup`
/// and `vision` send material there. On a local route those same stages run on
/// the local model, so they carry no charge.
///
/// Every stage the worker sends to a provider, `summary` included: it runs from the
/// same loop branch and settles the same way, so leaving it out was the one place
/// a repeat charge could still go unrecorded.
fn cloud_charge(
    cloud: bool,
    route: &Value,
    lesson: &Value,
    stage: &Stage,
    fingerprint: &StageFingerprint,
) -> Option<CloudCharge> {
    if !cloud || (!runs_on_provider(&stage.operation)
        && !(stage.operation == "asr" && route["provider"] == "DashScope")) {
        return None;
    }
    let provider = route["provider"].as_str()?;
    let model = route["model"].as_str()?;
    // The stage fingerprint is the logical identity of the request: the same
    // inputs, prompt, model and options hash alike, which is exactly when a
    // checkpoint is reused. A real rerun under it is a new attempt, so the
    // ledger shows how often one stage was bought.
    let context = serde_json::to_string(fingerprint).ok()?;
    Some(CloudCharge {
        stage: stage.operation.clone(),
        provider: provider.to_owned(),
        model: model.to_owned(),
        fingerprint: request_fingerprint(
            &stage.operation,
            provider,
            model,
            &context,
            &stage.key,
            None,
        ),
        text_chars: sent_text_chars(lesson, stage),
        images: stage.operation == "vision",
        lesson_id: lesson["id"].as_str().unwrap_or_default().to_owned(),
        asset_id: stage.asset.clone(),
        source_sha: stage
            .asset
            .as_deref()
            .and_then(|id| {
                lesson["assets"]
                    .as_array()?
                    .iter()
                    .find(|asset| asset["id"] == id)
            })
            .and_then(|asset| asset["sha256"].as_str())
            .map(str::to_owned),
    })
}

/// Upper bound on the text a stage hands the worker: the recorded results it
/// derives from. The worker composes the actual prompt, so this measures what it
/// was given, not the wire body.
fn sent_text_chars(lesson: &Value, stage: &Stage) -> i64 {
    stage
        .requires
        .iter()
        .filter(|key| !lesson["results"][key.as_str()].is_null())
        .map(|key| lesson["results"][key.as_str()].to_string().chars().count() as i64)
        .sum()
}

/// One recorded pipeline attempt, kept so it can be settled after the answer.
#[derive(Debug)]
struct StageAttempt {
    id: String,
    /// The route's model, used when the reply does not name one.
    model: String,
}

/// Write the pending row and return what settling it will need.
///
/// This goes through the same gate as the tutor command: a stage whose previous
/// attempt is still in flight, unprovable, or already billed-but-unusable is
/// **not** sent. Without this the pipeline had no duplicate-charge protection at
/// all — it recorded every resend and then made it anyway.
fn begin_stage_attempt(
    db: &mut rusqlite::Connection,
    charge: &CloudCharge,
) -> Result<StageAttempt> {
    match begin_attempt(
        db,
        &NewCloudRequest {
            stage: &charge.stage,
            provider: &charge.provider,
            model: &charge.model,
            fingerprint: &charge.fingerprint,
            text_chars: charge.text_chars,
            images: charge.images,
            lesson_id: Some(&charge.lesson_id),
            asset_id: charge.asset_id.as_deref(),
            source_sha: charge.source_sha.as_deref(),
        },
    )? {
        CloudAdmission::Allowed(admission) => Ok(StageAttempt {
            id: admission.attempt_id,
            model: charge.model.clone(),
        }),
        CloudAdmission::Blocked { reason, previous } => Err(format!(
            "{}（{} · {} · {}）",
            reason.message(),
            previous.stage,
            previous.provider.as_deref().unwrap_or("未知服务"),
            previous.model.as_deref().unwrap_or("未知模型"),
        )),
    }
}

/// How one pipeline call settled. The class of a failure decides between
/// `failed` (provably not billed) and `unknown` (may already be billed).
fn stage_outcome(reply: &std::result::Result<Value, WorkerFailure>, model: &str) -> AttemptOutcome {
    match reply {
        Ok(reply) => AttemptOutcome {
            state: CloudAttemptState::Succeeded,
            model: reply["model"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| Some(model.to_owned())),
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
    }
}

fn retry_workflow(lesson: &Value, profile: &str, local: bool) -> Result<Workflow> {
    if local
        && lesson["llm_route"].is_null()
        && lesson["status"]
            .as_str()
            .is_some_and(|status| status.starts_with("处理暂停"))
    {
        if let Ok(mut previous) = serde_json::from_value::<Workflow>(lesson["workflow_run"].clone())
        {
            if previous.cloud_plan.is_none()
                && previous.profile == profile
                && previous.check_input(lesson).is_ok()
            {
                previous.recover(false)?;
                return Ok(previous);
            }
        }
    }
    Workflow::for_lesson(lesson, profile)
}

pub(super) fn selected_profile() -> String {
    match std::env::var("CLASSROOM_ASR").as_deref() {
        Ok("starter") => "starter",
        Ok("whisper") => "whisper",
        _ => "qwen",
    }
    .into()
}

fn write_workflow(lesson: &mut Value, workflow: &Workflow) -> Result<()> {
    lesson["workflow_run"] = serde_json::to_value(workflow).map_err(err)?;
    Ok(())
}

/// Mirrors `STUDY_NOTE_VERSION` in `workers/ai/worker.py`; bump both together.
/// `the_note_schema_matches_the_worker` fails when they drift apart.
const STUDY_NOTE_SCHEMA: u32 = 2;

/// The parts of a run a fingerprint records, read from the same sources the
/// worker itself reads, so a mismatch means the two runs really would differ.
struct RunMeta {
    profile: String,
    local_llm: String,
    cloud: Option<Value>,
    prompt_digest: Option<String>,
    /// Measured model identities, keyed by directory name. Empty until the user
    /// has asked for a measurement, which is the honest default: an unmeasured
    /// model has no digest, and a fingerprint without one reuses results exactly
    /// as it did before identity existed.
    identities: std::collections::BTreeMap<String, classroom_storage::ModelIdentity>,
}

impl RunMeta {
    fn new(
        profile: &str,
        cloud: Option<Value>,
        prompt_digest: Option<String>,
        identities: std::collections::BTreeMap<String, classroom_storage::ModelIdentity>,
    ) -> Self {
        Self {
            profile: profile.into(),
            local_llm: local_llm(),
            cloud,
            prompt_digest,
            identities,
        }
    }

    fn fingerprint(&self, lesson: &Value, stage: &Stage) -> StageFingerprint {
        let notes = matches!(stage.operation.as_str(), "notes" | "summary");
        StageFingerprint {
            stage: stage.operation.clone(),
            schema_version: notes.then_some(STUDY_NOTE_SCHEMA),
            inputs: Some(stage_inputs(lesson, stage)),
            model: Some(self.model(&stage.operation)),
            // Only the stages that send a prompt carry prompt identity, so a
            // prompt edit never invalidates transcription it cannot affect.
            prompt: matches!(
                stage.operation.as_str(),
                "cleanup" | "notes" | "vision" | "summary"
            )
            .then(|| FingerprintPrompt {
                bundle_version: notes.then_some(STUDY_NOTE_SCHEMA),
                digest: self.prompt_digest.clone(),
            }),
            // The worker does not report its own version in this build, and the
            // prompt digest already covers the script that runs the stage.
            worker: notes.then(|| FingerprintWorker {
                version: None,
                note_schema: Some(STUDY_NOTE_SCHEMA),
            }),
            options: if self.profile == "cloud" && stage.operation == "asr" ||
                self.cloud.as_ref().is_some_and(|route| route["provider"] == "DashScope")
                    && runs_on_provider(&stage.operation)
            {
                self.cloud.clone()
            } else {
                stage_options(&stage.operation)
            },
        }
    }

    fn model(&self, operation: &str) -> FingerprintModel {
        let id = match operation {
            // The worker selects its ASR weights from this profile switch.
            "asr" if self.profile == "cloud" => self.cloud.as_ref()
                .and_then(|route| route["asr_model"].as_str()).map(str::to_owned),
            "asr" => Some(self.profile.clone()),
            "cleanup" | "notes" | "vision" | "summary" => match &self.cloud {
                Some(route) => route["model"].as_str().map(str::to_owned),
                None => Some(self.local_llm.clone()),
            },
            _ => None,
        };
        let identity = self.identity_for(operation);
        FingerprintModel {
            id,
            revision: identity.as_ref().map(|identity| identity.revision.clone()),
            digest: identity.map(|identity| identity.digest),
        }
    }

    /// The model identity a stage actually depends on, folded into one digest.
    ///
    /// `None` whenever anything the stage needs has not been measured. Filling a
    /// partial answer in would be worse than leaving it out: the fingerprint
    /// would claim to know the model while a weight swap went unnoticed, which is
    /// exactly the defect this exists to remove.
    ///
    /// A cloud stage has no local weights — the route's model string is its whole
    /// identity, and the provider is the one who decides what runs.
    fn identity_for(&self, operation: &str) -> Option<classroom_storage::ModelIdentity> {
        if self.cloud.is_some() && (runs_on_provider(operation) ||
            (self.profile == "cloud" && operation == "asr")) {
            return None;
        }
        let needed = stage_models(operation, &self.profile);
        if needed.is_empty() {
            return None;
        }
        let mut parts = Vec::with_capacity(needed.len());
        for name in needed {
            parts.push(self.identities.get(name)?);
        }
        // One model: keep its own digest, so a stage fingerprint can be traced back
        // to exactly one row in `model_catalog`. Folding a single value would make
        // every recorded digest differ from the one the measurement produced.
        if parts.len() == 1 {
            return Some(parts[0].clone());
        }
        Some(fold_identities(&parts))
    }
}

/// Which model directories a stage loads. Read from `workers/ai/worker.py`, where
/// the stage picks its own weights — a mismatch here means the fingerprint
/// records the wrong model, so the two have to be kept in step.
fn stage_models(operation: &str, profile: &str) -> Vec<&'static str> {
    match operation {
        "asr" => vec![match profile {
            "starter" => "faster-whisper-small.en",
            "whisper" => "faster-whisper-large-v3",
            _ => "Qwen3-ASR-1.7B",
        }],
        // The verifier is a whisper pass over the ASR output, plus the aligner.
        "verify" => vec!["faster-whisper-large-v3", "Qwen3-ForcedAligner-0.6B"],
        "speakers" => vec!["speaker-diarization-community-1"],
        // The local LLM is served by Ollama from outside the model store, so this
        // build cannot identify it. Naming it without a digest would be a claim it
        // cannot back.
        _ => Vec::new(),
    }
}

/// Combine several model identities into one, so a stage that loads two models
/// invalidates when either changes.
fn fold_identities(parts: &[&classroom_storage::ModelIdentity]) -> classroom_storage::ModelIdentity {
    use sha2::{Digest, Sha256};
    let mut fold = Sha256::new();
    let mut files = 0i64;
    let mut bytes = 0i64;
    let mut names = Vec::with_capacity(parts.len());
    for part in parts {
        fold.update(part.id.as_bytes());
        fold.update(b"\n");
        fold.update(part.digest.as_bytes());
        fold.update(b"\n");
        files += part.files;
        bytes += part.bytes;
        names.push(part.id.clone());
    }
    let digest = format!("{:x}", fold.finalize());
    classroom_storage::ModelIdentity {
        id: names.join("+"),
        revision: digest.chars().take(16).collect(),
        digest,
        files,
        bytes,
        computed_at: parts
            .first()
            .map(|part| part.computed_at.clone())
            .unwrap_or_default(),
    }
}

/// Content hashes of what the stage consumed: the immutable sources it reads and
/// the upstream stage artifacts it derives from.
fn stage_inputs(lesson: &Value, stage: &Stage) -> FingerprintInputs {
    FingerprintInputs {
        artifacts: stage
            .requires
            .iter()
            .filter_map(|key| lesson["artifacts"][key].as_str())
            .map(str::to_owned)
            .collect(),
        sources: stage
            .asset
            .as_deref()
            .and_then(|id| asset_sha(lesson, id))
            .into_iter()
            .collect(),
    }
}

fn asset_sha(lesson: &Value, id: &str) -> Option<String> {
    lesson["assets"]
        .as_array()?
        .iter()
        .find(|asset| asset["id"] == id)
        .and_then(|asset| asset["sha256"].as_str())
        .map(str::to_owned)
}

/// Stage parameters the worker hardcodes instead of exposing. Only values that
/// change a result are recorded.
fn stage_options(operation: &str) -> Option<Value> {
    matches!(operation, "asr" | "verify").then(|| json!({"language": "en"}))
}

fn local_llm() -> String {
    std::env::var("CLASSROOM_LLM").unwrap_or_else(|_| "qwen3.5:4b".into())
}

/// Content digest of the worker script. The prompts are inline strings in
/// `worker.py`, so hashing the script is the only prompt identity available
/// without editing the worker. It also changes when unrelated worker code
/// changes: that costs a rerun but never returns a stale result.
///
/// ponytail: whole-script digest; switch to a per-prompt digest once the worker
/// reports prompt versions itself.
fn prompt_digest(app: &tauri::AppHandle) -> Option<String> {
    let script = app.path().resource_dir().ok()?.join("worker.py");
    Some(format!("{:x}", Sha256::digest(std::fs::read(script).ok()?)))
}

fn reusable_checkpoint(
    root: &std::path::Path,
    lesson: &Value,
    stage: &Stage,
    fingerprint: &StageFingerprint,
) -> Option<Option<String>> {
    // Results recorded before fingerprints existed have nothing to compare
    // against, so they stay reusable; only a stage with a recorded fingerprint
    // is revalidated, and only against an equal one.
    let recorded = read_fingerprint(lesson, &stage.key);
    if recorded.is_none() && fingerprint.options.as_ref()
        .is_some_and(|options| options["provider"] == "DashScope") {
        return None;
    }
    if !fingerprint_reuses(recorded.as_ref(), fingerprint) {
        return None;
    }
    let hash = if stage.operation == "summary" {
        if lesson["summary"].is_null() || lesson["summary_dirty"] == true {
            return None;
        }
        lesson["summary_artifact"].as_str()
    } else {
        if lesson["results"][&stage.key].is_null() {
            return None;
        }
        lesson["artifacts"][&stage.key].as_str()
    };
    if let Some(hash) = hash {
        classroom_storage::read_artifact(root, hash).ok()?;
    }
    Some(hash.map(str::to_owned))
}

fn portable_artifact(root: &std::path::Path, operation: &str, output: &Value) -> Result<Value> {
    let mut artifact = output.clone();
    if operation == "vision" {
        for page in artifact.as_array_mut().into_iter().flatten() {
            if let Some(preview) = page["preview"].as_str() {
                let relative = std::path::Path::new(preview)
                    .strip_prefix(root)
                    .map_err(err)?;
                page["preview"] = json!(relative);
            }
        }
    }
    Ok(artifact)
}

/// Carry corrections made against an older note set onto the rerun's notes.
///
/// The correction key embeds the source row, and a rerun renumbers rows, so matching
/// on the row would duplicate the note instead of carrying the correction over. The
/// note that now holds the same kind and text receives the correction, which keeps it
/// attached to the content. A corrected note that the rerun dropped is appended back
/// so the learner's writing is never silently discarded.
fn keep_reviewed_notes(lesson: &mut Value, key: &str, aid: &str, output: &mut Value) {
    let Some(notes) = output.as_array_mut() else {
        return;
    };
    let previous: Vec<Value> = lesson["history"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|event| event["key"] == key)
        .into_iter()
        .flat_map(|event| event["old"].as_array())
        .flatten()
        .cloned()
        .collect();
    for item in previous {
        let legacy_key = format!(
            "{aid}/note/{}",
            json!([item["kind"], item["source"], item["text"]])
        );
        let edited = ["", "/status", "/category", "/assignment/status"]
            .iter()
            .any(|suffix| !lesson["edits"][format!("{legacy_key}{suffix}")].is_null());
        if !edited {
            continue;
        }
        match notes
            .iter()
            .position(|note| note["kind"] == item["kind"] && note["text"] == item["text"])
        {
            Some(index) => {
                let moved_key = format!(
                    "{aid}/note/{}",
                    json!([item["kind"], notes[index]["source"], item["text"]])
                );
                if moved_key != legacy_key {
                    for suffix in ["", "/status", "/category", "/assignment/status"] {
                        let from = format!("{legacy_key}{suffix}");
                        if let Some(value) = lesson["edits"][&from].as_str().map(str::to_owned) {
                            lesson["edits"][format!("{moved_key}{suffix}")] = json!(value);
                        }
                    }
                }
            }
            None => notes.push(item),
        }
    }
    for note in notes {
        if let Some(row) = note["source"].as_u64() {
            note["evidence_id"] = json!(format!("{aid}/row/{row}"));
        }
    }
}

fn stage_label(operation: &str) -> &'static str {
    match operation {
        "asr" => "转写与对齐",
        "speakers" => "区分说话人",
        "verify" => "复核转写",
        "cleanup" => "整理转录",
        "notes" => "生成笔记",
        "summary" => "整课笔记",
        _ => "分析课件",
    }
}

pub(super) fn start_dispatcher(app: tauri::AppHandle, pending: std::sync::mpsc::Receiver<String>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Duration;

    std::thread::spawn(move || {
        let full = Arc::new(AtomicBool::new(false));
        let starter = Arc::new(AtomicBool::new(false));
        while matches!(
            pending.recv_timeout(Duration::from_secs(5)),
            Ok(_) | Err(RecvTimeoutError::Timeout)
        ) {
            let state = app.state::<Store>();
            if !state
                .resources
                .lock()
                .map(|mut manager| manager.admits_work(&state.root))
                .unwrap_or(false)
            {
                continue;
            }
            for (cpu_only, slot) in [(false, &full), (true, &starter)] {
                if slot.load(Ordering::Acquire) {
                    continue;
                }
                let state = app.state::<Store>();
                let next = state.db.lock().ok().and_then(|db| {
                    let now = db
                        .query_row("SELECT unixepoch()", [], |row| row.get(0))
                        .ok()?;
                    let id = classroom_storage::next_queued_for_lane(&db, now, Some(cpu_only))
                        .ok()
                        .flatten()?;
                    let control = match JobControl::new() {
                        Ok(control) => Arc::new(control),
                        Err(error) => {
                            eprintln!("Could not prepare worker job: {error}");
                            return None;
                        }
                    };
                    state
                        .running_jobs
                        .lock()
                        .ok()?
                        .insert(id.clone(), Arc::clone(&control));
                    Some((id, control))
                });
                let Some((id, control)) = next else { continue };
                slot.store(true, Ordering::Release);
                let slot = Arc::clone(slot);
                let app = app.clone();
                std::thread::spawn(move || {
                    // Releasing the lane is `Drop`, not a statement at the end of
                    // the body. The old code reset the flag inside `if let Ok(db)`
                    // and after two `let _ =` calls, so a panic — or a poisoned
                    // database mutex — left this lane occupied for the rest of the
                    // session, silently halving the scheduler.
                    let _lane = LaneSlot(slot);
                    let result = tauri::async_runtime::block_on(process_lesson(
                        app.clone(),
                        id.clone(),
                        Arc::clone(&control),
                    ));
                    let state = app.state::<Store>();
                    match settle_finished_job(&state, &id, result, control.is_stopped()) {
                        Ok(()) => {}
                        Err(error) => eprintln!(
                            "课堂 {id} 的中断状态没能保存，队列记录已保留，下次启动会重试：{error}"
                        ),
                    }
                    if let Ok(mut running) = state.running_jobs.lock() {
                        running.remove(&id);
                    }
                    let _ = state.queue.send(String::new());
                });
            }
        }
    });
}

/// Releases one dispatcher lane when the job thread ends, by any route.
struct LaneSlot(Arc<std::sync::atomic::AtomicBool>);

impl Drop for LaneSlot {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Save what happened to a finished job and drop its queue row — together, or
/// not at all.
///
/// The two writes answer one question ("is there anything left to resume?"), and
/// splitting them is how a lesson ends up stuck on 「处理中 4/6」 forever: the
/// status write fails, the queue row is deleted anyway, and nothing will ever
/// look at that lesson again. Either both land, or the row survives and the next
/// start resumes it.
fn settle_finished_job(
    state: &Store,
    id: &str,
    result: Result<()>,
    stopped: bool,
) -> Result<()> {
    let mut db = state.db.lock().map_err(err)?;
    settle_finished(&mut db, id, result.err().map(|error| error.to_string()), stopped)
}

/// The transactional core of [`settle_finished_job`], split out so a test can
/// drive it with a plain connection and force the write to fail.
fn settle_finished(
    db: &mut rusqlite::Connection,
    id: &str,
    failure: Option<String>,
    stopped: bool,
) -> Result<()> {
    let tx = db.transaction().map_err(err)?;
    // A lesson that is gone cannot be resumed; deleting its row is the whole
    // point of this call, so a missing lesson is not an error.
    if let Ok(mut lesson) = load(&tx, id) {
        let changed = if stopped && lesson["status"] != "完成" {
            mark_stopped(&mut lesson);
            true
        } else if let Some(error) = failure {
            lesson["status"] = json!(format!("处理暂停 · {error}"));
            lesson["active_step"] = Value::Null;
            true
        } else {
            false
        };
        if changed {
            // `write_lesson`, not `save`: this already holds a transaction, and
            // `save` would open a second one.
            classroom_storage::write_lesson(&tx, &lesson)?;
        }
    }
    tx.execute("DELETE FROM jobs WHERE lesson=?1", [id])
        .map_err(err)?;
    tx.commit().map_err(err)
}

/// Lessons whose status claims work is happening while nothing is queued for
/// them.
///
/// Nothing runs at startup, so every such lesson is residue from a process that
/// died mid-stage. Left alone it reads 「处理中 4/6」 forever with no job behind
/// it and no way back (issue #22). The caller moves them to a paused state so the
/// user can press continue.
///
/// The queue table is the authority, not the status text: a lesson with a job row
/// is resumed by that row and must not be reported here as well.
pub(super) fn interrupted_lessons(db: &mut rusqlite::Connection) -> Result<Vec<String>> {
    let tx = db.transaction().map_err(err)?;
    let stranded: Vec<String> = {
        let mut statement = tx
            .prepare(
                "SELECT id FROM lessons
                  WHERE (status LIKE '处理中%' OR status = '等待恢复')
                    AND id NOT IN (SELECT lesson FROM jobs)
                  ORDER BY updated_at, id",
            )
            .map_err(err)?;
        let rows = statement.query_map([], |row| row.get(0)).map_err(err)?;
        rows.collect::<std::result::Result<Vec<String>, _>>()
            .map_err(err)?
    };
    for id in &stranded {
        // A cloud attempt left in flight lives in its own table and is settled by
        // `converge_stale_attempts`, which runs before this. Turning it into a
        // runnable job here would send the request a second time.
        let mut lesson = load(&tx, id)?;
        lesson["status"] = json!("处理暂停 · 上次处理被中断");
        lesson["active_step"] = Value::Null;
        classroom_storage::write_lesson(&tx, &lesson)?;
    }
    tx.commit().map_err(err)?;
    Ok(stranded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use classroom_storage::CloudErrorClass;

    const AID: &str = "asset-1";

    /// A migrated library with one claimed lesson. `claimed` matters: a lesson
    /// with no `library_id` is skipped by `sync_lesson`, so its `status` column
    /// would never be written and these tests would pass for the wrong reason.
    fn library_with(id: &str, status: &str, active_step: Option<&str>) -> rusqlite::Connection {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        classroom_storage::migrate_library_schema(&mut db, None).unwrap();
        db.execute(
            "INSERT INTO libraries(id, name, root_path) VALUES('lib', '课堂库', 'C:\\classroom')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO lessons(id, data, library_id, title, status, active_step, updated_at)
             VALUES(?1, ?2, 'lib', 'volume of revolution', ?3, ?4, '2026-11-30 12:18:02')",
            rusqlite::params![id, json!({"id": id}).to_string(), status, active_step],
        )
        .unwrap();
        db
    }

    fn status_of(db: &rusqlite::Connection, id: &str) -> (Option<String>, Option<String>) {
        db.query_row(
            "SELECT status, active_step FROM lessons WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    }

    fn queued(db: &rusqlite::Connection, id: &str) -> bool {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE lesson=?1)",
            [id],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
    }

    /// The exact shape issue #22 had: a status that says a stage is running, and
    /// no queue row behind it. Nothing would ever look at that lesson again.
    #[test]
    fn a_lesson_that_claims_to_be_processing_without_a_queue_row_is_marked_interrupted() {
        let id = "volume-of-revolution";
        let mut db = library_with(id, "处理中 4/6 · 整理转录", Some("asset-1/cleanup"));

        let stranded = interrupted_lessons(&mut db).unwrap();
        assert_eq!(stranded, vec![id.to_owned()]);

        let (status, step) = status_of(&db, id);
        assert_eq!(status.as_deref(), Some("处理暂停 · 上次处理被中断"));
        assert_eq!(step, None, "a stale active_step is what made it read as live");
    }

    /// A lesson that still has its queue row is resumed by that row. Reporting it
    /// here as well would reset a job that is about to run.
    #[test]
    fn a_lesson_with_a_queue_row_is_left_to_the_resume_path() {
        let id = "still-queued";
        let mut db = library_with(id, "处理中 2/6 · 转录", Some("asset-1/asr"));
        db.execute("INSERT INTO jobs(lesson) VALUES(?1)", [id]).unwrap();

        assert!(interrupted_lessons(&mut db).unwrap().is_empty());
        assert_eq!(
            status_of(&db, id).0.as_deref(),
            Some("处理中 2/6 · 转录"),
            "the resume path owns this lesson"
        );
    }

    #[test]
    fn a_finished_lesson_is_never_rewritten() {
        let id = "finished";
        let mut db = library_with(id, "完成", None);
        assert!(interrupted_lessons(&mut db).unwrap().is_empty());
        assert_eq!(status_of(&db, id).0.as_deref(), Some("完成"));
    }

    /// The whole point of doing both writes in one transaction: when the status
    /// cannot be saved, the queue row must survive so the next start resumes it.
    #[test]
    fn a_status_write_that_fails_keeps_the_queue_row() {
        let id = "cannot-save";
        let mut db = library_with(id, "处理中 4/6 · 整理转录", Some("asset-1/cleanup"));
        db.execute("INSERT INTO jobs(lesson) VALUES(?1)", [id]).unwrap();
        // Force the status write to fail.
        db.execute_batch(
            "CREATE TRIGGER refuse_update BEFORE UPDATE ON lessons
             BEGIN SELECT RAISE(ABORT, 'no room'); END;",
        )
        .unwrap();

        let settled = settle_finished(&mut db, id, None, true);
        assert!(settled.is_err(), "the write really did fail");
        assert!(
            queued(&db, id),
            "deleting the queue row without saving the status is how a lesson gets stranded"
        );
    }

    #[test]
    fn a_finished_job_saves_its_status_and_drops_the_queue_row_together() {
        let id = "genuinely-finished";
        let mut db = library_with(id, "处理中 6/6 · 整课笔记", None);
        db.execute("INSERT INTO jobs(lesson) VALUES(?1)", [id]).unwrap();

        settle_finished(&mut db, id, Some("服务商拒绝".into()), false).unwrap();
        assert!(!queued(&db, id));
        let (status, step) = status_of(&db, id);
        assert_eq!(status.as_deref(), Some("处理暂停 · 服务商拒绝"));
        assert_eq!(step, None);
    }

    /// Whether a second job could take the lane right now. Runs on its own
    /// thread because that is what the other job is: the dispatcher gives every
    /// lesson its own thread, and the interactive commands run on another.
    fn another_job_gets_the_lane(lane: &Mutex<()>) -> bool {
        std::thread::scope(|scope| scope.spawn(|| lane.try_lock().is_ok()).join().unwrap())
    }

    #[test]
    fn a_cloud_stage_leaves_the_lane_free_for_another_job() {
        let lane = Mutex::new(());
        let _held = hold_lane(&lane, holds_lane("notes", true)).unwrap();
        assert!(
            another_job_gets_the_lane(&lane),
            "a stage waiting on the provider runs no local model and must not hold the lane"
        );
    }

    #[test]
    fn a_local_stage_holds_the_lane_even_with_a_cloud_route_configured() {
        let lane = Mutex::new(());
        let _held = hold_lane(&lane, holds_lane("asr", true)).unwrap();
        assert!(
            !another_job_gets_the_lane(&lane),
            "local inference must stay exclusive whenever the cloud route is in use"
        );
    }

    #[test]
    fn only_provider_answered_stages_release_the_lane() {
        // Every operation `Workflow::for_lesson` can build, with whether the lane
        // is held while a cloud route answers that stage.
        let cloud_lane = [
            ("asr", true),
            ("speakers", true),
            ("verify", true),
            ("cleanup", false),
            ("notes", false),
            ("vision", false),
            ("summary", false),
        ];
        for (operation, held) in cloud_lane {
            assert_eq!(
                holds_lane(operation, true),
                held,
                "cloud route, stage {operation}"
            );
            assert!(
                holds_lane(operation, false),
                "a local route always holds the lane, stage {operation}"
            );
        }
    }

    #[test]
    fn a_lane_released_for_a_cloud_stage_is_taken_again_by_the_next_local_stage() {
        let lane = Mutex::new(());
        for operation in ["cleanup", "notes", "summary"] {
            let guard = hold_lane(&lane, holds_lane(operation, true)).unwrap();
            assert!(another_job_gets_the_lane(&lane), "stage {operation}");
            drop(guard);
        }
        let _held = hold_lane(&lane, holds_lane("asr", true)).unwrap();
        assert!(
            !another_job_gets_the_lane(&lane),
            "the lane must come back before a local model runs"
        );
    }

    #[test]
    fn a_run_record_names_the_worker_build_that_produced_it() {
        let record = run_metadata("2.1.0-rc.1", 1200, &json!("abc"), "qwen", json!("qwen3.5:4b"));
        assert_eq!(record["worker_version"], json!("2.1.0-rc.1"));
        assert_eq!(record["duration_ms"], json!(1200));
        assert_eq!(record["source_sha256"], json!("abc"));
        assert_eq!(record["asr"], json!("qwen"));
        assert_eq!(record["llm"], json!("qwen3.5:4b"));
    }

    #[test]
    fn a_run_never_claims_the_desktop_version_as_the_worker_version() {
        // A worker that reports nothing is recorded as unknown, not as the
        // desktop release that happens to be running it.
        let unknown = run_metadata("unknown", 0, &json!("abc"), "starter", json!("local"));
        assert_eq!(unknown["worker_version"], json!("unknown"));
        assert_ne!(unknown["worker_version"], json!(env!("CARGO_PKG_VERSION")));
    }

    /// A lesson whose first note was corrected by the learner before a rerun.
    fn corrected_lesson() -> Value {
        let notes_key = format!("{AID}/notes");
        let mut lesson = json!({
            "results": {},
            "history": [{
                "key": notes_key,
                "old": [
                    {"kind": "task", "source": 0, "text": "Do 1-5"},
                    {"kind": "knowledge", "source": 5, "text": "Definition"}
                ]
            }],
            "edits": {}
        });
        let legacy = format!("{AID}/note/{}", json!(["task", 0, "Do 1-5"]));
        lesson["edits"][legacy] = json!("Do 1-3");
        lesson
    }

    #[test]
    fn a_rerun_moves_a_correction_onto_the_note_that_replaced_it() {
        let mut lesson = corrected_lesson();
        let key = format!("{AID}/notes");
        // The rerun renumbers rows: the same content now sits on row 2.
        let mut output = json!([
            {"kind": "task", "source": 2, "text": "Do 1-5"},
            {"kind": "knowledge", "source": 7, "text": "Definition"}
        ]);

        keep_reviewed_notes(&mut lesson, &key, AID, &mut output);

        let notes = output.as_array().unwrap();
        assert_eq!(
            notes.len(),
            2,
            "a correction must move to the new row, not duplicate the note"
        );
        let moved = format!("{AID}/note/{}", json!(["task", 2, "Do 1-5"]));
        assert_eq!(lesson["edits"][&moved], json!("Do 1-3"));
    }

    #[test]
    fn a_corrected_note_without_a_replacement_is_kept() {
        let mut lesson = corrected_lesson();
        let key = format!("{AID}/notes");
        let mut output = json!([{"kind": "knowledge", "source": 0, "text": "Definition"}]);

        keep_reviewed_notes(&mut lesson, &key, AID, &mut output);

        let notes = output.as_array().unwrap();
        assert_eq!(
            notes.len(),
            2,
            "a dropped note must fall back to the corrected copy"
        );
        assert!(notes.iter().any(|note| note["text"] == "Do 1-5"));
    }

    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("classroom-fingerprint-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn stage(key: &str, operation: &str, requires: &[String]) -> Stage {
        Stage {
            key: key.into(),
            asset: Some(AID.into()),
            operation: operation.into(),
            requires: requires.to_vec(),
        }
    }

    fn meta(digest: &str) -> RunMeta {
        RunMeta {
            profile: "qwen".into(),
            local_llm: "qwen3.5:4b".into(),
            cloud: None,
            prompt_digest: Some(digest.into()),
            identities: std::collections::BTreeMap::new(),
        }
    }

    /// A measured model, the way `identity_from_dir` would produce it.
    fn measured(id: &str, digest: &str) -> classroom_storage::ModelIdentity {
        classroom_storage::ModelIdentity {
            id: id.into(),
            revision: digest.chars().take(16).collect(),
            digest: digest.into(),
            files: 1,
            bytes: 1024,
            computed_at: "2026-12-01 10:00:00".into(),
        }
    }

    #[test]
    fn a_measured_model_puts_its_digest_into_the_stage_fingerprint() {
        let mut meta = meta("prompt-a");
        meta.identities.insert(
            "Qwen3-ASR-1.7B".into(),
            measured("Qwen3-ASR-1.7B", &"a".repeat(64)),
        );
        let asr = meta.model("asr");
        assert_eq!(asr.digest.as_deref(), Some("a".repeat(64).as_str()));
        assert_eq!(asr.revision.as_deref(), Some("a".repeat(16).as_str()));
    }

    /// The defect this exists for: swapping the weights behind the same model name
    /// has to invalidate the stage. Before identities existed, nothing changed.
    #[test]
    fn swapping_the_weights_behind_one_model_invalidates_the_stage() {
        let lesson = json!({"assets": [{"id": AID, "sha256": "s"}], "llm_route": Value::Null});
        let stage = stage(&format!("{AID}/asr"), "asr", &[]);

        let mut before = meta("prompt-a");
        before.identities.insert(
            "Qwen3-ASR-1.7B".into(),
            measured("Qwen3-ASR-1.7B", &"a".repeat(64)),
        );
        let recorded = before.fingerprint(&lesson, &stage);

        let mut after = meta("prompt-a");
        after.identities.insert(
            "Qwen3-ASR-1.7B".into(),
            measured("Qwen3-ASR-1.7B", &"b".repeat(64)),
        );
        let current = after.fingerprint(&lesson, &stage);

        assert_ne!(
            recorded, current,
            "换权重必须让 asr 阶段的指纹改变，否则旧转录会被当成仍然有效"
        );
        assert!(
            !classroom_storage::fingerprint_reuses(Some(&recorded), &current),
            "指纹不同就不能复用检查点"
        );
    }

    /// A stage that loads two models must react to either of them changing.
    #[test]
    fn a_two_model_stage_reacts_to_either_model_changing() {
        let lesson = json!({"assets": [{"id": AID, "sha256": "s"}], "llm_route": Value::Null});
        let stage = stage(&format!("{AID}/verify"), "verify", &[]);

        let mut base = meta("prompt-a");
        base.identities.insert(
            "faster-whisper-large-v3".into(),
            measured("faster-whisper-large-v3", &"1".repeat(64)),
        );
        base.identities.insert(
            "Qwen3-ForcedAligner-0.6B".into(),
            measured("Qwen3-ForcedAligner-0.6B", &"2".repeat(64)),
        );
        let recorded = base.fingerprint(&lesson, &stage);

        let mut swapped = meta("prompt-a");
        swapped.identities.insert(
            "faster-whisper-large-v3".into(),
            measured("faster-whisper-large-v3", &"1".repeat(64)),
        );
        swapped.identities.insert(
            "Qwen3-ForcedAligner-0.6B".into(),
            measured("Qwen3-ForcedAligner-0.6B", &"3".repeat(64)),
        );
        assert_ne!(recorded, swapped.fingerprint(&lesson, &stage));
    }

    /// Half a measurement is not a measurement: the fingerprint stays without a
    /// digest rather than claiming a model it has not seen.
    #[test]
    fn a_partially_measured_stage_records_no_digest() {
        let mut meta = meta("prompt-a");
        meta.identities.insert(
            "faster-whisper-large-v3".into(),
            measured("faster-whisper-large-v3", &"1".repeat(64)),
        );
        let verify = meta.model("verify");
        assert!(verify.digest.is_none(), "缺一个模型就不能声称知道模型");
        assert!(verify.revision.is_none());
    }

    /// An unmeasured library behaves exactly as before: no digest, results reuse.
    #[test]
    fn an_unmeasured_library_keeps_the_old_reuse_behaviour() {
        let lesson = json!({"assets": [{"id": AID, "sha256": "s"}], "llm_route": Value::Null});
        let stage = stage(&format!("{AID}/asr"), "asr", &[]);
        let recorded = meta("prompt-a").fingerprint(&lesson, &stage);
        let current = meta("prompt-a").fingerprint(&lesson, &stage);
        assert!(recorded.model.as_ref().unwrap().digest.is_none());
        assert!(classroom_storage::fingerprint_reuses(Some(&recorded), &current));
    }

    /// A cloud stage has no local weights, so measuring the model store must not
    /// make it look identified.
    #[test]
    fn a_cloud_stage_carries_no_local_model_digest() {
        let mut meta = meta("prompt-a");
        meta.cloud = Some(json!({"provider": "OpenAI", "model": "gpt-4.1-mini"}));
        meta.identities.insert(
            "Qwen3-ASR-1.7B".into(),
            measured("Qwen3-ASR-1.7B", &"a".repeat(64)),
        );
        let notes = meta.model("notes");
        assert_eq!(notes.id.as_deref(), Some("gpt-4.1-mini"));
        assert!(notes.digest.is_none());
    }

    /// A lesson whose stage `key` already finished, plus the upstream artifact
    /// a notes stage derives from.
    fn lesson_with(root: &std::path::Path, key: &str) -> Value {
        let hash = classroom_storage::publish_artifact(root, &json!([{"text": key}])).unwrap();
        let mut lesson = json!({
            "assets": [{"id": AID, "kind": "audio", "sha256": "source-hash"}],
            "llm_route": Value::Null,
        });
        lesson["results"][key] = json!([{"kind": "task", "text": "Do 1-5"}]);
        lesson["artifacts"][key] = json!(hash);
        lesson["artifacts"][format!("{AID}/cleanup")] = json!("cleanup-artifact");
        lesson
    }

    fn recorded(mut lesson: Value, stage: &Stage, fingerprint: &StageFingerprint) -> Value {
        write_fingerprint(&mut lesson, &stage.key, fingerprint).unwrap();
        lesson
    }

    /// The shapes the user's library actually has: 1.0 lessons carry no
    /// `workflow_run` at all, 2.0 lessons carry one, and neither has a
    /// fingerprint. All three must keep reusing finished stages.
    #[test]
    fn a_stage_finished_before_fingerprints_still_reuses() {
        let root = Scratch::new();
        let notes = stage(
            &format!("{AID}/notes"),
            "notes",
            &[format!("{AID}/cleanup")],
        );
        let base = lesson_with(&root.0, &notes.key);

        let mut null_workflow = base.clone();
        null_workflow["workflow_run"] = Value::Null;
        let mut staged_workflow = base.clone();
        staged_workflow["workflow_run"] = json!({
            "nodes": [{"key": notes.key, "asset": AID, "operation": "notes", "requires": []}],
            "completed": {}
        });

        for lesson in [base, null_workflow, staged_workflow] {
            let fingerprint = meta("prompt-a").fingerprint(&lesson, &notes);
            assert!(
                reusable_checkpoint(&root.0, &lesson, &notes, &fingerprint).is_some(),
                "a result without a recorded fingerprint must stay reusable"
            );
        }
    }

    #[test]
    fn a_matching_fingerprint_reuses_the_stage() {
        let root = Scratch::new();
        let notes = stage(
            &format!("{AID}/notes"),
            "notes",
            &[format!("{AID}/cleanup")],
        );
        let lesson = lesson_with(&root.0, &notes.key);
        let fingerprint = meta("prompt-a").fingerprint(&lesson, &notes);
        let lesson = recorded(lesson, &notes, &fingerprint);

        assert!(reusable_checkpoint(&root.0, &lesson, &notes, &fingerprint).is_some());
    }

    /// The whole point of per-stage input identity: a prompt edit reruns the
    /// note extraction but leaves transcription, which it cannot affect, alone.
    #[test]
    fn a_prompt_change_recomputes_notes_and_keeps_asr() {
        let root = Scratch::new();
        let asr = stage(&format!("{AID}/asr"), "asr", &[]);
        let notes = stage(
            &format!("{AID}/notes"),
            "notes",
            &[format!("{AID}/cleanup")],
        );
        let before = meta("prompt-old");
        let after = meta("prompt-new");

        let lesson = lesson_with(&root.0, &asr.key);
        let fingerprint = before.fingerprint(&lesson, &asr);
        let lesson = recorded(lesson, &asr, &fingerprint);
        assert!(
            reusable_checkpoint(&root.0, &lesson, &asr, &after.fingerprint(&lesson, &asr))
                .is_some(),
            "transcription does not depend on the prompt"
        );

        let lesson = lesson_with(&root.0, &notes.key);
        let fingerprint = before.fingerprint(&lesson, &notes);
        let lesson = recorded(lesson, &notes, &fingerprint);
        assert!(
            reusable_checkpoint(
                &root.0,
                &lesson,
                &notes,
                &after.fingerprint(&lesson, &notes)
            )
            .is_none(),
            "extraction must rerun under a changed prompt"
        );
    }

    #[test]
    fn a_note_schema_bump_recomputes_notes() {
        let root = Scratch::new();
        let notes = stage(
            &format!("{AID}/notes"),
            "notes",
            &[format!("{AID}/cleanup")],
        );
        let lesson = lesson_with(&root.0, &notes.key);
        let fingerprint = meta("prompt-a").fingerprint(&lesson, &notes);
        let lesson = recorded(lesson, &notes, &fingerprint);

        let mut bumped = fingerprint;
        bumped.schema_version = Some(STUDY_NOTE_SCHEMA + 1);

        assert!(reusable_checkpoint(&root.0, &lesson, &notes, &bumped).is_none());
    }

    #[test]
    fn a_changed_model_recomputes_the_stage() {
        let root = Scratch::new();
        let notes = stage(
            &format!("{AID}/notes"),
            "notes",
            &[format!("{AID}/cleanup")],
        );
        let lesson = lesson_with(&root.0, &notes.key);
        let fingerprint = meta("prompt-a").fingerprint(&lesson, &notes);
        let lesson = recorded(lesson, &notes, &fingerprint);

        let mut local = meta("prompt-a");
        local.local_llm = "qwen3.5:9b".into();
        assert!(reusable_checkpoint(
            &root.0,
            &lesson,
            &notes,
            &local.fingerprint(&lesson, &notes)
        )
        .is_none());

        let mut cloud = meta("prompt-a");
        cloud.cloud = Some(json!({"provider": "OpenAI", "model": "gpt-4.1-mini"}));
        assert!(reusable_checkpoint(
            &root.0,
            &lesson,
            &notes,
            &cloud.fingerprint(&lesson, &notes)
        )
        .is_none());
    }

    #[test]
    fn a_changed_upstream_artifact_recomputes_the_stage() {
        let root = Scratch::new();
        let notes = stage(
            &format!("{AID}/notes"),
            "notes",
            &[format!("{AID}/cleanup")],
        );
        let fingerprint = meta("prompt-a");
        let before = lesson_with(&root.0, &notes.key);
        let fingerprint = fingerprint.fingerprint(&before, &notes);
        let lesson = recorded(before, &notes, &fingerprint);

        let mut after = lesson.clone();
        after["artifacts"][format!("{AID}/cleanup")] = json!("rebuilt-cleanup-artifact");
        let fingerprint = meta("prompt-a").fingerprint(&after, &notes);

        assert!(reusable_checkpoint(&root.0, &after, &notes, &fingerprint).is_none());
    }

    /// A lesson carrying the upstream results the billable stages read.
    fn cloud_lesson() -> Value {
        let mut lesson = json!({"assets": [{"id": AID, "kind": "audio", "sha256": "source-hash"}]});
        lesson["results"][format!("{AID}/asr")] =
            json!([{"start": 0.0, "end": 1.5, "text": "the integral of x"}]);
        lesson["results"][format!("{AID}/cleanup")] = json!([{"text": "The integral of x."}]);
        lesson
    }

    fn cloud_route() -> Value {
        json!({"provider": "OpenAI", "model": "gpt-4.1-mini"})
    }

    fn failed(class: CloudErrorClass) -> std::result::Result<Value, WorkerFailure> {
        Err(WorkerFailure {
            class,
            http: None,
            message: "provider failed".into(),
        })
    }

    /// `(state, error_class)` of one ledger row.
    fn ledger(db: &rusqlite::Connection, id: &str) -> (String, Option<String>) {
        db.query_row(
            "SELECT state, error_class FROM cloud_requests WHERE attempt_id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    }

    /// The gap this task closes: `notes`, `cleanup` and `vision` write their
    /// request before it leaves the machine, and a failure settles it instead of
    /// leaving a row that looks in flight forever.
    #[test]
    fn every_billable_stage_records_its_request_and_its_failure() {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        classroom_storage::migrate_library_schema(&mut db, None).unwrap();
        let lesson = cloud_lesson();
        let route = cloud_route();

        for stage in [
            stage(
                &format!("{AID}/cleanup"),
                "cleanup",
                &[format!("{AID}/asr")],
            ),
            stage(
                &format!("{AID}/notes"),
                "notes",
                &[format!("{AID}/cleanup")],
            ),
            stage(&format!("{AID}/vision"), "vision", &[]),
        ] {
            let fingerprint = meta("prompt-a").fingerprint(&lesson, &stage);
            let charge = cloud_charge(true, &route, &lesson, &stage, &fingerprint)
                .expect("a cloud lesson bills these three stages");

            let first = begin_stage_attempt(&mut db, &charge).unwrap();
            assert_eq!(
                ledger(&db, &first.id),
                ("pending".to_owned(), None),
                "{} must be recorded before the request exists",
                stage.key
            );

            let refused = stage_outcome(&failed(CloudErrorClass::PreSend), &first.model);
            classroom_storage::finish_attempt(&db, &first.id, &refused).unwrap();
            assert_eq!(
                ledger(&db, &first.id),
                ("failed".to_owned(), Some("pre_send".to_owned())),
                "{} provably never left, so it settles as failed",
                stage.key
            );

            let second = begin_stage_attempt(&mut db, &charge).unwrap();
            let chain: (i64, Option<String>) = db
                .query_row(
                    "SELECT attempt_no, retry_of FROM cloud_requests WHERE attempt_id=?1",
                    [&second.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(
                chain,
                (2, Some(first.id.clone())),
                "{} reruns under one identity and points back at the first try",
                stage.key
            );

            let ambiguous = stage_outcome(&failed(CloudErrorClass::Ambiguous), &second.model);
            classroom_storage::finish_attempt(&db, &second.id, &ambiguous).unwrap();
            assert_eq!(
                ledger(&db, &second.id),
                ("unknown".to_owned(), Some("ambiguous".to_owned())),
                "{} may already be billed, so only the user may move it",
                stage.key
            );

            let open: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM cloud_requests WHERE state='pending'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(open, 0, "no stage may leave its ledger row pending");

            // This is the case the gate exists for: the previous attempt may have
            // been billed, so the pipeline must stop instead of sending again.
            let blocked = begin_stage_attempt(&mut db, &charge)
                .expect_err("an unresolved attempt must not be resent on its own");
            assert!(
                blocked.contains("未自动重发"),
                "{} should explain why it stopped, got: {blocked}",
                stage.key
            );

            // The user decides they are not retrying, which releases the gate.
            classroom_storage::record_user_decision(
                &db,
                &second.id,
                CloudAttemptState::Abandoned,
            )
            .unwrap();
            let third = begin_stage_attempt(&mut db, &charge).unwrap();
            let numbered: i64 = db
                .query_row(
                    "SELECT attempt_no FROM cloud_requests WHERE attempt_id=?1",
                    [&third.id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(numbered, 3, "{} keeps numbering across the decision", stage.key);
            let answered = stage_outcome(
                &Ok(json!({"answer": "ok", "usage": {"total_tokens": 12}})),
                &third.model,
            );
            classroom_storage::finish_attempt(&db, &third.id, &answered).unwrap();
            assert_eq!(
                ledger(&db, &third.id),
                ("succeeded".to_owned(), None),
                "{} answered, so it settles as succeeded",
                stage.key
            );
        }
    }

    /// A local route runs the same stages on the local model, and the analysis
    /// stages never leave the machine: neither spends money, so neither is billed.
    #[test]
    fn a_local_route_or_a_local_stage_never_touches_the_ledger() {
        let lesson = cloud_lesson();
        let route = cloud_route();
        let notes = stage(&format!("{AID}/notes"), "notes", &[]);
        let fingerprint = meta("prompt-a").fingerprint(&lesson, &notes);
        assert!(
            cloud_charge(false, &route, &lesson, &notes, &fingerprint).is_none(),
            "a local model costs nothing to record"
        );
        for operation in ["asr", "speakers", "verify"] {
            let other = stage(&format!("{AID}/{operation}"), operation, &[]);
            let fingerprint = meta("prompt-a").fingerprint(&lesson, &other);
            assert!(
                cloud_charge(true, &route, &lesson, &other, &fingerprint).is_none(),
                "{operation} does not bill a provider"
            );
        }
        assert!(cloud_charge(true, &route, &lesson, &notes, &fingerprint).is_some());
    }

    /// `summary` answers from the route like the per-asset stages do, so it is the
    /// fourth thing that can be bought twice if it goes unrecorded.
    #[test]
    fn a_summary_that_uses_the_route_is_recorded() {
        let lesson = cloud_lesson();
        let route = cloud_route();
        let summary = stage("summary", "summary", &[]);
        let fingerprint = meta("prompt-a").fingerprint(&lesson, &summary);
        let charge = cloud_charge(true, &route, &lesson, &summary, &fingerprint)
            .expect("a routed summary is a billable request");
        assert_eq!(charge.stage, "summary");
        assert_eq!(charge.provider, route["provider"].as_str().unwrap());
        assert!(
            cloud_charge(false, &route, &lesson, &summary, &fingerprint).is_none(),
            "a local summary costs nothing to record"
        );
    }

    /// The stage fingerprint is the ledger's notion of "the same request", so a
    /// real rerun is a new attempt under one identity rather than a new identity.
    #[test]
    fn one_stage_identity_covers_every_real_retry_of_it() {
        let lesson = cloud_lesson();
        let notes = stage(
            &format!("{AID}/notes"),
            "notes",
            &[format!("{AID}/cleanup")],
        );
        let fingerprint = meta("prompt-a").fingerprint(&lesson, &notes);
        let first = cloud_charge(true, &cloud_route(), &lesson, &notes, &fingerprint).unwrap();
        let again = cloud_charge(true, &cloud_route(), &lesson, &notes, &fingerprint).unwrap();
        assert_eq!(first.fingerprint, again.fingerprint);

        let switched = cloud_charge(
            true,
            &json!({"provider": "OpenAI", "model": "gpt-4.1-mini-2024"}),
            &lesson,
            &notes,
            &fingerprint,
        )
        .unwrap();
        assert_ne!(
            first.fingerprint, switched.fingerprint,
            "another model is another request"
        );

        let reprompted = cloud_charge(
            true,
            &cloud_route(),
            &lesson,
            &notes,
            &meta("prompt-b").fingerprint(&lesson, &notes),
        )
        .unwrap();
        assert_ne!(
            first.fingerprint, reprompted.fingerprint,
            "another prompt is another request"
        );
        assert!(!first.images);

        let vision = stage(&format!("{AID}/vision"), "vision", &[]);
        let vision = cloud_charge(
            true,
            &cloud_route(),
            &lesson,
            &vision,
            &meta("prompt-a").fingerprint(&lesson, &vision),
        )
        .unwrap();
        assert!(vision.images, "a page analysis sends pictures");
    }
    /// The invariant this task adds: the lane is held exactly while a model runs.
    /// A reused checkpoint runs nothing, so another job must get the lane.
    #[test]
    fn a_reused_checkpoint_does_not_hold_the_model_lane() {
        let lane = std::sync::Mutex::new(());
        let reused = begin_stage(&lane, Some(Some("artifact".into())), true).unwrap();
        assert!(matches!(&reused, StageWork::Reused(Some(_))));
        assert!(
            another_job_gets_the_lane(&lane),
            "reusing a checkpoint must not lock another job out"
        );
        drop(reused);

        let bare = begin_stage(&lane, Some(None), true).unwrap();
        assert!(matches!(&bare, StageWork::Reused(None)));
        assert!(another_job_gets_the_lane(&lane));
    }

    #[test]
    fn a_stage_that_runs_holds_the_model_lane_until_it_returns() {
        let lane = std::sync::Mutex::new(());
        {
            let running = begin_stage(&lane, None, true).unwrap();
            assert!(matches!(&running, StageWork::Running(Some(_))));
            assert!(
                !another_job_gets_the_lane(&lane),
                "a running stage must hold the lane"
            );
        }
        assert!(
            another_job_gets_the_lane(&lane),
            "the lane must come back when the stage returns"
        );
    }

    #[test]
    fn a_provider_answered_stage_starts_without_the_lane() {
        let lane = std::sync::Mutex::new(());
        // notes over a cloud route runs no local model, so it must not hold.
        let work = begin_stage(&lane, None, holds_lane("notes", true)).unwrap();
        assert!(matches!(&work, StageWork::Running(None)));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert!(
                    lane.try_lock().is_ok(),
                    "another job must be able to take the lane"
                );
            });
        });
        drop(work);
        // The same operation on a local route still asks for it.
        let local = begin_stage(&lane, None, holds_lane("notes", false)).unwrap();
        assert!(matches!(&local, StageWork::Running(Some(_))));
    }

    /// `STUDY_NOTE_SCHEMA` is a mirror of the worker constant; this fails as soon
    /// as someone bumps only one side. ponytail: silently skips when the worker
    /// script is not next to the checkout.
    #[test]
    fn the_note_schema_matches_the_worker() {
        let script =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../workers/ai/worker.py");
        let Ok(text) = std::fs::read_to_string(script) else {
            return;
        };
        let value: u32 = text
            .lines()
            .find_map(|line| line.strip_prefix("STUDY_NOTE_VERSION = "))
            .and_then(|value| value.trim().parse().ok())
            .expect("worker.py must declare STUDY_NOTE_VERSION");
        assert_eq!(value, STUDY_NOTE_SCHEMA, "bump the mirror in jobs.rs too");
    }
}
