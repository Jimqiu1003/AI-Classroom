use super::worker::{Worker, WorkerFailure};
use super::{err, job_control::JobControl, settle_attempt, validate_route, Result, Store};
use classroom_storage::{
    begin_attempt, fingerprint_reuses, latest_attempt_for_fingerprint, load, read_fingerprint,
    request_fingerprint, save, write_fingerprint, AttemptOutcome, CloudAttemptState,
    FingerprintInputs, FingerprintModel, FingerprintPrompt, FingerprintWorker, NewAttempt, Stage,
    StageFingerprint, Workflow,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::{Manager, State};

#[tauri::command]
pub(super) fn enqueue(
    state: State<Store>,
    id: String,
    route: Option<Value>,
    assets: Option<Vec<String>>,
    priority: Option<u8>,
    profile: Option<String>,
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
        classroom_storage::rank_job(&tx, &id, priority.unwrap_or(1))?;
        let profile = profile.unwrap_or_else(selected_profile);
        if !matches!(profile.as_str(), "starter" | "whisper" | "qwen") {
            return Err("未知处理配置".into());
        }
        if profile == "starter" && route.is_some() {
            return Err("Starter 只运行本地音频转录，请关闭云端处理或选择 Full".into());
        }
        let workflow = retry_workflow(&current, &profile, route.is_none())?;
        current["approved_assets"] = json!(assets);
        current["llm_route"] = json!(route);
        current["status"] = json!("已排队");
        current["active_step"] = Value::Null;

        write_workflow(&mut current, &workflow)?;
        save(&tx, &current)?;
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
        save(&tx, &lesson)?;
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
        let cloud = !initial["llm_route"].is_null();
        if cloud {
            let ids: Vec<_> = initial["assets"]
                .as_array()
                .ok_or("课堂资料无效")?
                .iter()
                .map(|asset| &asset["id"])
                .collect();
            if json!(ids) != initial["approved_assets"] {
                return Err("资料已变更，请重新授权云端处理".into());
            }
        }
        workflow.recover(cloud)?;
        for asset in initial["assets"].as_array().into_iter().flatten() {
            classroom_storage::verify_external_source(asset)?;
        }

        let meta = RunMeta::new(&workflow.profile, &initial, prompt_digest(&app));
        let mut worker = Worker::for_profile(&app, workflow.profile.clone(), Arc::clone(&control));
        while let Some(stage) = workflow.next_ready()?.cloned() {
            control.check()?;
            // A stage the provider answers is a network wait, so the lane stays
            // free while it runs. Every other stage takes the lane for its whole
            // body, which is where the local model actually runs.
            let _guard = hold_lane(resource, holds_lane(&stage.operation, cloud))?;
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
            let lane = match begin_stage(resource, checkpoint, holds_lane(&stage.operation, cloud))? {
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
            let attempt = match cloud_charge(
                cloud,
                &initial["llm_route"],
                &lesson,
                &stage,
                &stage_fingerprint,
            ) {
                Some(charge) => {
                    let mut db = state.db.lock().map_err(err)?;
                    Some(begin_stage_attempt(&mut db, &charge)?)
                }
                None => None,
            };

            let started = std::time::Instant::now();
            let reply = {
                // Holding the lane means inference: the reuse path already left.
                let _lane = lane;
                worker.call_with_attempt(
                    json!({
                        "stage":stage.operation, "route":initial["llm_route"], "asset":asset, "run_id":workflow.id(),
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
                if cloud && runs_on_provider(&stage.operation) {
                    latest["runs"][&stage.key]["llm"] = initial["llm_route"].clone();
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

/// Stages the cloud route can answer instead of a local model.
///
/// These are the same four operations `Workflow::recover` treats as unconfirmed
/// cloud work, because they are the same set the worker can send upstream.
fn runs_on_provider(operation: &str) -> bool {
    matches!(operation, "cleanup" | "notes" | "vision" | "summary")
}

/// Whether a stage needs the lane before it runs.
///
/// A provider-answered stage uploads text or pages and then waits on a network
/// reply; the machine runs no model, so another job may hold the lane meanwhile.
/// Everything else keeps exclusive use, exactly as before.
fn holds_lane(operation: &str, cloud: bool) -> bool {
    !(cloud && runs_on_provider(operation))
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
        None if holds => Ok(StageWork::Running(Some(lane.lock().map_err(err)?))),
        None => Ok(StageWork::Running(None)),
    }
}

/// Stages the cloud route can answer instead of a local model.
fn runs_on_provider(operation: &str) -> bool {
    matches!(operation, "cleanup" | "notes" | "vision" | "summary")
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
}

/// Only a lesson with a cloud route pays a provider, and only `notes`, `cleanup`
/// and `vision` send material there. On a local route those same stages run on
/// the local model, so they carry no charge.
///
/// ponytail: `summary` also answers from the route; it stays outside the ledger
/// until this loop records it. Add `| "summary"` here and settle it like the
/// other three.
fn cloud_charge(
    cloud: bool,
    route: &Value,
    lesson: &Value,
    stage: &Stage,
    fingerprint: &StageFingerprint,
) -> Option<CloudCharge> {
    if !cloud || !matches!(stage.operation.as_str(), "notes" | "cleanup" | "vision") {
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
struct StageAttempt {
    id: String,
    /// The route's model, used when the reply does not name one.
    model: String,
}

/// Write the pending row and return what settling it will need. `retry_of` names
/// the previous attempt under the same fingerprint, so a stage that really reruns
/// leaves a chain instead of a pile of indistinguishable rows.
fn begin_stage_attempt(
    db: &mut rusqlite::Connection,
    charge: &CloudCharge,
) -> Result<StageAttempt> {
    let attempt_id = uuid::Uuid::new_v4().to_string();
    let retry_of = latest_attempt_for_fingerprint(db, &charge.fingerprint)?
        .and_then(|previous| previous.attempt_id);
    begin_attempt(
        db,
        &NewAttempt {
            attempt_id: &attempt_id,
            retry_of: retry_of.as_deref(),
            stage: &charge.stage,
            provider: &charge.provider,
            model: &charge.model,
            fingerprint: &charge.fingerprint,
            text_chars: charge.text_chars,
            images: charge.images,
        },
    )?;
    Ok(StageAttempt {
        id: attempt_id,
        model: charge.model.clone(),
    })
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
            if previous.profile == profile && previous.check_input(lesson).is_ok() {
                previous.recover(false)?;
                return Ok(previous);
            }
        }
    }
    Workflow::for_lesson(lesson, profile)
}

fn selected_profile() -> String {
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
}

impl RunMeta {
    fn new(profile: &str, lesson: &Value, prompt_digest: Option<String>) -> Self {
        Self {
            profile: profile.into(),
            local_llm: local_llm(),
            cloud: (!lesson["llm_route"].is_null()).then(|| lesson["llm_route"].clone()),
            prompt_digest,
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
            options: stage_options(&stage.operation),
        }
    }

    fn model(&self, operation: &str) -> FingerprintModel {
        let id = match operation {
            // The worker selects its ASR weights from this profile switch.
            "asr" => Some(self.profile.clone()),
            "cleanup" | "notes" | "vision" | "summary" => match &self.cloud {
                Some(route) => route["model"].as_str().map(str::to_owned),
                None => Some(self.local_llm.clone()),
            },
            _ => None,
        };
        FingerprintModel {
            id,
            revision: None,
            digest: None,
        }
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
    if !fingerprint_reuses(read_fingerprint(lesson, &stage.key).as_ref(), fingerprint) {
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
                    let result = tauri::async_runtime::block_on(process_lesson(
                        app.clone(),
                        id.clone(),
                        Arc::clone(&control),
                    ));
                    let state = app.state::<Store>();
                    if let Ok(db) = state.db.lock() {
                        if let Ok(mut lesson) = load(&db, &id) {
                            if control.is_stopped() && lesson["status"] != "完成" {
                                mark_stopped(&mut lesson);
                                let _ = save(&db, &lesson);
                            } else if let Err(error) = result {
                                lesson["status"] = json!(format!("处理暂停 · {error}"));
                                lesson["active_step"] = Value::Null;
                                let _ = save(&db, &lesson);
                            }
                        }
                        let _ = db.execute("DELETE FROM jobs WHERE lesson=?1", [&id]);
                        if let Ok(mut running) = state.running_jobs.lock() {
                            running.remove(&id);
                        }
                    }
                    slot.store(false, Ordering::Release);
                    let _ = state.queue.send(String::new());
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use classroom_storage::CloudErrorClass;

    const AID: &str = "asset-1";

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
        let record = run_metadata("2.0.0rc1", 1200, &json!("abc"), "qwen", json!("qwen3.5:4b"));
        assert_eq!(record["worker_version"], json!("2.0.0rc1"));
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
        }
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

            let third = begin_stage_attempt(&mut db, &charge).unwrap();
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

    /// A local route runs the same three stages on the local model, and the other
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
        for operation in ["asr", "speakers", "verify", "summary"] {
            let other = stage(&format!("{AID}/{operation}"), operation, &[]);
            let fingerprint = meta("prompt-a").fingerprint(&lesson, &other);
            assert!(
                cloud_charge(true, &route, &lesson, &other, &fingerprint).is_none(),
                "{operation} does not bill a provider"
            );
        }
        assert!(cloud_charge(true, &route, &lesson, &notes, &fingerprint).is_some());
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

    /// Asked from a thread of its own: a shared reference in this thread cannot
    /// stand in for a held lock the way `try_lock` can.
    fn another_job_gets_the_lane(lane: &std::sync::Mutex<()>) -> bool {
        std::thread::scope(|scope| scope.spawn(|| lane.try_lock().is_ok()).join().unwrap())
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
