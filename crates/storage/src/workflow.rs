use super::{err, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;

const WORKFLOW_VERSION: u32 = 1;
const CLOUD_APPROVAL_VERSION: u32 = 1;

/// A reviewed BYOK text/vision plan. Audio inference is local in this contract.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CloudPlan {
    version: u32,
    route: Value,
    scope_digest: String,
}

impl CloudPlan {
    pub fn for_lesson(lesson: &Value, profile: &str, route: &Value) -> Result<Self> {
        let assets: Vec<_> = lesson["assets"]
            .as_array()
            .ok_or("课堂资料无效")?
            .iter()
            .map(|asset| {
                if !asset["sha256"].as_str().is_some_and(|sha| {
                    sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
                }) {
                    return Err("资料缺少完整性记录，请重新导入后再授权云端处理".into());
                }
                Ok(json!({
                    "id": asset["id"], "kind": asset["kind"], "name": asset["name"],
                    "sha256": asset["sha256"]
                }))
            })
            .collect::<Result<_>>()?;
        let scope = json!({
            "version": CLOUD_APPROVAL_VERSION,
            "lesson": lesson["id"], "title": lesson["title"], "course": lesson["course"],
            "assets": assets, "edits": lesson["edits"], "profile": profile, "route": route,
        });
        Ok(Self {
            version: CLOUD_APPROVAL_VERSION,
            route: route.clone(),
            scope_digest: format!("{:x}", Sha256::digest(scope.to_string().as_bytes())),
        })
    }

    pub fn approval(&self) -> &str {
        &self.scope_digest
    }

    pub fn route(&self) -> &Value {
        &self.route
    }

    pub fn check(&self, lesson: &Value, profile: &str) -> Result<()> {
        if *self != Self::for_lesson(lesson, profile, &self.route)? {
            return Err("资料、课程或人工修订已变更，请重新授权云端处理".into());
        }
        Ok(())
    }
}

/// Stages the BYOK text and vision route can answer.
pub fn runs_on_provider(operation: &str) -> bool {
    matches!(operation, "cleanup" | "notes" | "vision" | "summary")
}

/// Lesson key that holds one recorded fingerprint per stage key.
const FINGERPRINTS: &str = "stage_fingerprints";

/// What produced one stage result.
///
/// Every part is optional on purpose. A result written before fingerprints
/// existed reads back as a fingerprint whose parts are absent, and metadata
/// this build cannot observe stays absent instead of being invented. An absent
/// part never triggers a rerun by itself — see [`fingerprint_reuses`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct StageFingerprint {
    pub stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<FingerprintInputs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<FingerprintModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<FingerprintPrompt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<FingerprintWorker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Value>,
}

/// Content hashes of everything the stage consumed: upstream stage artifacts and
/// the immutable source assets.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FingerprintInputs {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FingerprintModel {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FingerprintPrompt {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FingerprintWorker {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note_schema: Option<u32>,
}

/// Read the fingerprint recorded with a stage result.
///
/// A missing key, an explicit null, or a payload this build cannot parse all
/// read back as `None`, which the reuse rule treats as legacy.
pub fn read_fingerprint(lesson: &Value, key: &str) -> Option<StageFingerprint> {
    serde_json::from_value(lesson[FINGERPRINTS][key].clone())
        .ok()
        .flatten()
}

pub fn write_fingerprint(
    lesson: &mut Value,
    key: &str,
    fingerprint: &StageFingerprint,
) -> Result<()> {
    let value = serde_json::to_value(fingerprint).map_err(err)?;
    lesson[FINGERPRINTS][key] = value;
    Ok(())
}

/// Reuse rule that keeps pre-fingerprint lessons working.
///
/// A stored result is only revalidated when both sides carry a fingerprint.
/// When the lesson has none — every 1.0 lesson, and any stage finished before
/// this existed — the checkpoint stays reusable exactly as before.
pub fn fingerprint_reuses(recorded: Option<&StageFingerprint>, current: &StageFingerprint) -> bool {
    recorded.is_none_or(|recorded| recorded == current)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Workflow {
    id: String,
    version: u32,
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_plan: Option<CloudPlan>,
    inputs: Vec<(String, Value)>,
    pub nodes: Vec<Stage>,
    pub active: Option<String>,
    pub completed: BTreeMap<String, Option<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Stage {
    pub key: String,
    pub asset: Option<String>,
    pub operation: String,
    pub requires: Vec<String>,
}

impl Workflow {
    pub fn for_lesson(lesson: &Value, profile: &str) -> Result<Self> {
        let mut workflow = Self {
            id: Uuid::new_v4().to_string(),
            version: WORKFLOW_VERSION,
            profile: profile.into(),
            cloud_plan: None,
            inputs: inputs(lesson)?,
            nodes: Vec::new(),
            active: None,
            completed: BTreeMap::new(),
        };
        let mut note_keys = Vec::new();
        for asset in lesson["assets"].as_array().ok_or("课堂资料无效")? {
            let id = asset["id"].as_str().ok_or("课堂资料缺少 ID")?;
            if asset["kind"] == "audio" {
                workflow.push(Some(id), "asr", &[]);
                if profile == "starter" {
                    continue;
                }
                if profile == "cloud" {
                    workflow.push(Some(id), "cleanup", &["asr"]);
                    workflow.push(Some(id), "notes", &["asr", "cleanup"]);
                } else {
                    workflow.push(Some(id), "speakers", &[]);
                    workflow.push(Some(id), "verify", &["asr"]);
                    workflow.push(Some(id), "cleanup", &["asr", "verify"]);
                    workflow.push(Some(id), "notes", &["cleanup", "speakers"]);
                }
            } else if profile != "starter" {
                workflow.push(Some(id), "vision", &[]);
                workflow.push(Some(id), "notes", &["vision"]);
            } else {
                continue;
            }
            note_keys.push(format!("{id}/notes"));
        }
        if profile != "starter" {
            workflow.nodes.push(Stage {
                key: "summary".into(),
                asset: None,
                operation: "summary".into(),
                requires: note_keys,
            });
        }
        Ok(workflow)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn check_input(&self, lesson: &Value) -> Result<()> {
        if self.version != WORKFLOW_VERSION || self.inputs != inputs(lesson)? {
            return Err("课堂资料或处理配置已变化，请重新安排任务".into());
        }
        Ok(())
    }

    pub fn next_ready(&self) -> Result<Option<&Stage>> {
        if self.active.is_some() {
            return Err("上一个阶段的状态尚未解决".into());
        }
        let mut pending = self
            .nodes
            .iter()
            .filter(|node| !self.completed.contains_key(&node.key));
        let ready = pending.find(|node| {
            node.requires
                .iter()
                .all(|key| self.completed.contains_key(key))
        });
        if ready.is_none()
            && self
                .nodes
                .iter()
                .any(|node| !self.completed.contains_key(&node.key))
        {
            return Err("处理流程的阶段依赖无法满足".into());
        }
        Ok(ready)
    }

    pub fn start(&mut self, key: &str) -> Result<()> {
        if !self.next_ready()?.is_some_and(|stage| stage.key == key) {
            return Err("处理阶段尚未就绪".into());
        }
        self.active = Some(key.into());
        Ok(())
    }

    pub fn finish(&mut self, key: &str, artifact: Option<String>) -> Result<()> {
        if self.active.as_deref() != Some(key) {
            return Err("处理阶段与正在执行的任务不一致".into());
        }
        self.completed.insert(key.into(), artifact);
        self.active = None;
        Ok(())
    }

    pub fn recover(&mut self, cloud: bool) -> Result<()> {
        if let Some(key) = self.active.as_deref() {
            let operation = self
                .nodes
                .iter()
                .find(|node| node.key == key)
                .ok_or("找不到上次执行的阶段")?
                .operation
                .as_str();
            if cloud && (runs_on_provider(operation) || (self.profile == "cloud" && operation == "asr")) {
                return Err("上次云端请求的结果未经确认，请核对后重新授权".into());
            }
        }
        self.active = None;
        Ok(())
    }

    fn push(&mut self, asset: Option<&str>, operation: &str, requires: &[&str]) {
        let local_key =
            |stage: &str| asset.map_or_else(|| stage.into(), |id| format!("{id}/{stage}"));
        self.nodes.push(Stage {
            key: local_key(operation),
            asset: asset.map(str::to_owned),
            operation: operation.into(),
            requires: requires.iter().map(|stage| local_key(stage)).collect(),
        });
    }
}

fn inputs(lesson: &Value) -> Result<Vec<(String, Value)>> {
    lesson["assets"]
        .as_array()
        .ok_or("课堂资料无效")?
        .iter()
        .map(|asset| {
            let id = asset["id"].as_str().ok_or("课堂资料缺少 ID")?;
            Ok((id.to_owned(), asset["sha256"].clone()))
        })
        .collect()
}
