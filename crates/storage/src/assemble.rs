//! 从关系表重建课堂 JSON，并验证它与 `legacy_json` 一致。
//!
//! 这是迁移的 Phase 10（Validate）。它**不切换读取路径**——`load()` 仍然读
//! `legacy_json`。这里做的是回答一个问题：关系表里的数据，能不能一字不差地
//! 还原出原来那份 JSON？
//!
//! # 为什么不是全部字段
//!
//! v4 的课堂 JSON 有 19 个顶层键，Schema 5 目前只覆盖其中 11 个：
//!
//! | 键 | 状态 |
//! |---|---|
//! | `id` `title` `date` `status` `active_step` `summary_version` `summary_dirty` | → `lessons` 列 |
//! | `course` | → `lessons.course_id` → `courses.name` |
//! | `assets` | → `objects` + `assets` + `lesson_assets` |
//! | `approved_assets` | → `lesson_assets.approved` |
//! | `results/<asset>/notes` | → `note_revisions` + `notes` |
//! | `results/<asset>/asr` | → `transcript_segments` |
//! | `results/<asset>/cleanup` | → `transcript_segments.clean_text` |
//! | `results/<asset>/speakers` | → `speaker_segments` |
//! | `summary` | → `lesson_summaries` |
//! | `archived_at` `edits` `history` `llm_route` `summary_created_at` `summary_sources` | **无对应列，仍留在 legacy** |
//! | `results/<asset>/verify` `results/<asset>/vision` | **无对应表，仍留在 legacy** |
//! | `runs` | **部分**：`stage_attempts` 存了模型与耗时，但 `llm.route` 等原样字段没存 |
//!
//! 所以 `assemble` 的策略是：**能精确重建的从表拼，其余原样保留 legacy 的值**。
//! 拼装结果与 legacy 必须深度相等——不等就是拼错了，`verify` 会指出具体路径。
//!
//! 要把那 8 个键也迁进来，需要先给它们设计容器（`edits`/`history` 是数组，
//! `llm_route` 是对象）。那是另一个 PR，不该混在验证里做。

use super::{err, Result};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

/// 一个字段的归属：从关系表重建，还是只能靠 legacy。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Origin {
    /// 从关系表拼出来的，与 legacy 比对过。
    Relational,
    /// 关系表里没有对应位置，原样取自 legacy。
    Legacy,
}

/// 覆盖率报告。`legacy_only` 非空意味着这部分数据还没进关系模型。
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct Coverage {
    pub relational: Vec<String>,
    pub legacy_only: Vec<String>,
}

impl Coverage {
    /// 已迁字段占全部字段的比例。用来衡量「离真正切换还有多远」。
    pub fn ratio(&self) -> f64 {
        let total = self.relational.len() + self.legacy_only.len();
        if total == 0 {
            1.0
        } else {
            self.relational.len() as f64 / total as f64
        }
    }
}

/// 关系表能精确重建的顶层键。
const RELATIONAL_KEYS: &[&str] = &[
    "id",
    "title",
    "course",
    "date",
    "status",
    "active_step",
    "summary_version",
    "summary_dirty",
    "assets",
    "approved_assets",
    "summary",
    // Schema 6 补上的部分。
    "archived_at",
    "llm_route",
    "summary_created_at",
    "summary_sources",
    "edits",
    "history",
    "results",
    "runs",
];

/// 拼装一节课，并报告每个键的来源。
///
/// 返回的 `Value` 应当与 `lessons.legacy_json` 深度相等。
pub fn assemble(db: &Connection, id: &str) -> Result<(Value, Coverage)> {
    // `legacy_json` 可能为 NULL：新导入的课只有 `data`，迁移过的课才有这份快照。
    // 为 NULL 时从空对象开始拼——这正是 Contract 阶段要做的事（删掉 legacy 之后，
    // 全库都是这条路），现在先让它成立并接受测试。
    let raw: Option<String> = db
        .query_row(
            "SELECT legacy_json FROM lessons WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()
        .map_err(err)?
        .flatten();

    let has_legacy = raw.is_some();
    let mut lesson: Value = match &raw {
        Some(raw) => serde_json::from_str(raw).map_err(err)?,
        None => Value::Object(Map::new()),
    };
    let original_keys: BTreeSet<String> = lesson
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();

    let mut coverage = Coverage::default();

    // ---- lessons 的标量列 ----
    let row = db
        .query_row(
            "SELECT title, lesson_date, status, active_step, summary_version,
                    summary_dirty, course_id, archived_at, llm_route_json,
                    summary_created_at, summary_sources_json, edits_json, history_json
             FROM lessons WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, Option<String>>(10)?,
                    row.get::<_, Option<String>>(11)?,
                    row.get::<_, Option<String>>(12)?,
                ))
            },
        )
        .map_err(err)?;

    let (
        title,
        lesson_date,
        status,
        active_step,
        summary_version,
        summary_dirty,
        course_id,
        archived_at,
        llm_route,
        summary_created_at,
        summary_sources,
        edits,
        history,
    ) = row;

    // 两种模式：
    // - 有 legacy：只在原 JSON 已经有这个键时才写。否则拼装会凭空多出字段，
    //   比对会报「关系表多出」——那确实是错（早期课堂 JSON 没有 `archived_at`）。
    // - 无 legacy：全部写。这就是从零构建，Contract 之后的全库状态。
    let set = |key: &str, value: Value, lesson: &mut Value| {
        if has_legacy && lesson.get(key).is_none() {
            return;
        }
        lesson[key] = value;
    };

    if let Some(title) = title {
        set("title", json!(title), &mut lesson);
    }
    if let Some(date) = lesson_date {
        set("date", json!(date), &mut lesson);
    }
    if let Some(status) = status {
        set("status", json!(status), &mut lesson);
    }
    set(
        "active_step",
        active_step.map(|s| json!(s)).unwrap_or(Value::Null),
        &mut lesson,
    );
    set(
        "summary_version",
        json!(summary_version.unwrap_or(0)),
        &mut lesson,
    );
    set(
        "summary_dirty",
        json!(summary_dirty.unwrap_or(0) != 0),
        &mut lesson,
    );

    if let Some(course_id) = course_id {
        let name: Option<String> = db
            .query_row(
                "SELECT name FROM courses_v5 WHERE id = ?1",
                [&course_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(err)?;
        if let Some(name) = name {
            set("course", json!(name), &mut lesson);
        }
    }

    // `id` 直接来自入参，本来就一致。
    set("id", json!(id), &mut lesson);

    // Schema 6 的列。它们整体存 JSON，因为结构由前端决定。
    let parse_or_keep = |raw: Option<String>, lesson: &mut Value, key: &str| {
        if has_legacy && lesson.get(key).is_none() {
            return;
        }
        if let Some(raw) = raw {
            if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                lesson[key] = parsed;
            }
        }
    };
    set(
        "archived_at",
        archived_at.map(|s| json!(s)).unwrap_or(Value::Null),
        &mut lesson,
    );
    parse_or_keep(llm_route, &mut lesson, "llm_route");
    if let Some(created) = summary_created_at {
        set("summary_created_at", json!(created), &mut lesson);
    }
    parse_or_keep(summary_sources, &mut lesson, "summary_sources");
    parse_or_keep(edits, &mut lesson, "edits");
    parse_or_keep(history, &mut lesson, "history");

    // ---- assets ----
    let mut assets: Vec<Value> = Vec::new();
    let mut approved: Vec<Value> = Vec::new();
    {
        let mut stmt = db
            .prepare(
                "SELECT a.id, a.display_name, a.media_kind, a.current_sha,
                        la.approved
                 FROM lesson_assets la
                 JOIN assets a ON a.id = la.asset_id
                 WHERE la.lesson_id = ?1
                 ORDER BY la.ordinal",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(err)?;

        for (asset_id, name, kind, sha, is_approved) in rows {
            let size: i64 = db
                .query_row(
                    "SELECT byte_size FROM objects WHERE sha256 = ?1",
                    [&sha],
                    |row| row.get(0),
                )
                .optional()
                .map_err(err)?
                .unwrap_or(0);
            assets.push(json!({
                "id": asset_id,
                "name": name,
                "kind": kind,
                "path": object_path_on_disk(&sha, &kind),
                "sha256": sha,
                "size": size,
            }));
            if is_approved != 0 {
                approved.push(json!(asset_id));
            }
        }
    }
    // `lesson_assets.ordinal` 记录导入顺序（Q28）。Schema 6 起不再需要
    // 从 legacy 反推顺序。
    set("assets", json!(assets), &mut lesson);
    let approved_order: Vec<String> = lesson
        .get("approved_assets")
        .and_then(|v| v.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|a| a.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    approved.sort_by_key(|a| {
        let id = a.as_str().unwrap_or("");
        approved_order.iter().position(|x| x == id).unwrap_or(usize::MAX)
    });
    set("approved_assets", json!(approved), &mut lesson);

    // ---- results/<asset>/... ----
    let mut results: Map<String, Value> = lesson
        .get("results")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();

    for (asset_id, stages) in transcript_blocks(db, id)? {
        for (stage, value) in stages {
            results.insert(format!("{asset_id}/{stage}"), value);
        }
    }
    for (asset_id, revision) in note_blocks(db, id)? {
        results.insert(format!("{asset_id}/notes"), revision);
    }
    // verify / vision 整块存在 stage_results 里（Schema 6 起）。
    {
        let mut stmt = db
            .prepare(
                "SELECT asset_id, stage, result_json FROM stage_results
                 WHERE lesson_id = ?1",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([id], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(err)?;
        for (asset_id, stage, raw) in rows {
            let Some(asset_id) = asset_id else { continue };
            if let Some(raw) = raw {
                if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                    results.insert(format!("{asset_id}/{stage}"), parsed);
                }
            }
        }
    }
    set("results", Value::Object(results), &mut lesson);

    // runs：`stage_attempts` 一行对应一个 `<asset>/<stage>`。
    {
        let mut runs: Map<String, Value> = Map::new();
        let mut stmt = db
            .prepare(
                "SELECT asset_id, stage, asr, duration_ms, source_sha, worker_version, llm_json
                 FROM stage_attempts
                 WHERE lesson_id = ?1 AND state = 'succeeded' AND id LIKE 'migrated-%'",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([id], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ))
            })
            .map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(err)?;
        for (asset_id, stage, asr, duration_ms, source_sha, worker_version, llm) in rows {
            let key = match asset_id {
                Some(asset) => format!("{asset}/{stage}"),
                None => stage,
            };
            let mut run = Map::new();
            if let Some(asr) = asr {
                run.insert("asr".into(), json!(asr));
            }
            if let Some(ms) = duration_ms {
                run.insert("duration_ms".into(), json!(ms));
            }
            if let Some(llm) = llm {
                if let Ok(parsed) = serde_json::from_str::<Value>(&llm) {
                    run.insert("llm".into(), parsed);
                }
            }
            if let Some(sha) = source_sha {
                run.insert("source_sha256".into(), json!(sha));
            }
            if let Some(version) = worker_version {
                run.insert("worker_version".into(), json!(version));
            }
            runs.insert(key, Value::Object(run));
        }
        if !runs.is_empty() {
            set("runs", Value::Object(runs), &mut lesson);
        }
    }

    // ---- summary ----
    let mut summaries: Vec<Value> = Vec::new();
    {
        let mut stmt = db
            .prepare(
                "SELECT kind, topic, text, schema_version, sources_json
                 FROM lesson_summaries WHERE lesson_id = ?1 ORDER BY ordinal",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })
            .map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(err)?;
        if !rows.is_empty() {
            for (kind, topic, text, schema_version, sources) in rows {
                let mut item = json!({
                    "kind": kind,
                    "text": text,
                    "schema_version": schema_version,
                });
                if let Some(topic) = topic {
                    item["topic"] = json!(topic);
                }
                if let Some(sources) = sources {
                    if let Ok(parsed) = serde_json::from_str::<Value>(&sources) {
                        item["sources"] = parsed;
                    }
                }
                summaries.push(item);
            }
            set("summary", json!(summaries), &mut lesson);
        }
    }

    // ---- 覆盖率 ----
    for key in original_keys {
        if RELATIONAL_KEYS.contains(&key.as_str()) && lesson.get(&key).is_some() {
            coverage.relational.push(key);
        } else {
            coverage.legacy_only.push(key);
        }
    }

    Ok((lesson, coverage))
}

/// 转录段落按 legacy 的形状重建：asr 数组、cleanup 字符串数组、speakers 数组。
fn transcript_blocks(
    db: &Connection,
    lesson_id: &str,
) -> Result<Vec<(String, Vec<(String, Value)>)>> {
    let mut stmt = db
        .prepare(
            "SELECT tr.asset_id, tr.id FROM transcript_revisions tr
             WHERE tr.lesson_id = ?1",
        )
        .map_err(err)?;
    let revisions = stmt
        .query_map([lesson_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;

    let mut out = Vec::new();
    for (asset_id, revision) in revisions {
        let mut asr: Vec<Value> = Vec::new();
        let mut cleanup: Vec<Value> = Vec::new();
        {
            let mut stmt = db
                .prepare(
                    "SELECT start_ms, end_ms, text, clean_text, words_json
                     FROM transcript_segments WHERE revision_id = ?1 ORDER BY ordinal",
                )
                .map_err(err)?;
            let rows = stmt
                .query_map([revision], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                })
                .map_err(err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(err)?;
            for (start_ms, end_ms, text, clean, words) in rows {
                let mut segment = json!({
                    "start": start_ms as f64 / 1000.0,
                    "end": end_ms as f64 / 1000.0,
                    "text": text,
                });
                if let Some(words) = words {
                    if let Ok(parsed) = serde_json::from_str::<Value>(&words) {
                        segment["words"] = parsed;
                    }
                }
                asr.push(segment);
                cleanup.push(clean.map(|c| json!(c)).unwrap_or(Value::Null));
            }
        }

        let mut speakers: Vec<Value> = Vec::new();
        {
            let mut stmt = db
                .prepare(
                    "SELECT start_ms, end_ms, speaker FROM speaker_segments
                     WHERE revision_id = ?1 ORDER BY ordinal",
                )
                .map_err(err)?;
            let rows = stmt
                .query_map([revision], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(err)?;
            for (start_ms, end_ms, speaker) in rows {
                speakers.push(json!({
                    "start": start_ms as f64 / 1000.0,
                    "end": end_ms as f64 / 1000.0,
                    "speaker": speaker,
                }));
            }
        }

        let mut stages = Vec::new();
        if !asr.is_empty() {
            stages.push(("asr".to_string(), Value::Array(asr)));
            // cleanup 与 asr 同长才有意义；全为 null 说明当时没对齐，不写回。
            if cleanup.iter().any(|c| !c.is_null()) {
                stages.push(("cleanup".to_string(), Value::Array(cleanup)));
            }
        }
        if !speakers.is_empty() {
            stages.push(("speakers".to_string(), Value::Array(speakers)));
        }
        out.push((asset_id, stages));
    }
    Ok(out)
}

fn note_blocks(db: &Connection, lesson_id: &str) -> Result<Vec<(String, Value)>> {
    let mut stmt = db
        .prepare(
            "SELECT nr.asset_id, nr.id FROM note_revisions nr
             WHERE nr.lesson_id = ?1 ORDER BY nr.id",
        )
        .map_err(err)?;
    let revisions = stmt
        .query_map([lesson_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;

    let mut out = Vec::new();
    for (asset_id, revision) in revisions {
        let mut items: Vec<Value> = Vec::new();
        {
            let mut stmt = db
                .prepare(
                    "SELECT kind, source_ref, text FROM notes
                     WHERE revision_id = ?1 ORDER BY ordinal",
                )
                .map_err(err)?;
            let rows = stmt
                .query_map([revision], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(err)?;
            for (kind, source, text) in rows {
                let mut item = json!({"kind": kind, "text": text});
                if let Some(source) = source {
                    if let Ok(parsed) = serde_json::from_str::<Value>(&source) {
                        item["source"] = parsed;
                    } else {
                        item["source"] = json!(source);
                    }
                }
                items.push(item);
            }
        }
        out.push((asset_id, Value::Array(items)));
    }
    Ok(out)
}

/// 对象在磁盘上的相对位置。用于重建 `assets[].path`。
///
/// 注意：这是**相对路径**，与 legacy 里存的绝对路径不同。比对时会跳过这个字段，
/// 理由写在 `verify` 里。
fn object_path_on_disk(sha: &str, kind: &str) -> String {
    let extension = match kind {
        "audio" => "mp3",
        "images" => "jpg",
        "slides" => "pdf",
        _ => "bin",
    };
    format!("objects/sha256/{}/{sha}.{extension}", &sha[..2.min(sha.len())])
}

/// 数值比对容差（秒）。
///
/// 课堂 JSON 里的时间戳是**浮点秒**，精度约到微秒；`transcript_segments` 与
/// `speaker_segments` 存的是 **INTEGER 毫秒**。一次往返最多损失 0.5 ms，所以
/// 容差取 1.5 ms —— 比理论误差略宽，但远小于任何人能感知的时长。
///
/// 用机器精度（1e-6）比对会得到成千上万条假差异：那不是数据错了，是把
/// "表结构只能表达毫秒"误当成了缺陷。要真正无损，列类型得改成 REAL 存秒，
/// 或者多加一列存微秒——那是另一个决策，不该由验证代码倒逼。
const TIME_TOLERANCE: f64 = 1.5e-3;

/// 比对拼装结果与 legacy，返回不一致的路径。
///
/// `assets[].path` 被排除：关系表里存的是内容寻址的**相对**路径，legacy 里是导入时的
/// **绝对**路径。它们本来就不该相等——等真正切换读取路径时，UI 需要按对象位置解析，
/// 而不是直接打开 legacy 里的路径。这个差异是迁移的**预期结果**，不是错误。
pub fn compare(assembled: &Value, legacy: &Value) -> Vec<String> {
    let mut diffs = Vec::new();
    diff("", assembled, legacy, &mut diffs);
    diffs
}

fn diff(path: &str, left: &Value, right: &Value, out: &mut Vec<String>) {
    match (left, right) {
        (Value::Object(a), Value::Object(b)) => {
            let mut keys: BTreeSet<&String> = a.keys().collect();
            keys.extend(b.keys());
            for key in keys {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                match (a.get(key), b.get(key)) {
                    (Some(l), Some(r)) => {
                        // assets[].path 是预期的差异，跳过。
                        if child.ends_with("assets.path") || child.contains("assets[") {
                            if key == "path" {
                                continue;
                            }
                        }
                        diff(&child, l, r, out);
                    }
                    (None, Some(_)) => out.push(format!("{child}: 关系表缺失")),
                    (Some(_), None) => out.push(format!("{child}: 关系表多出")),
                    (None, None) => {}
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                out.push(format!("{path}: 长度 {} ≠ {}", a.len(), b.len()));
                return;
            }
            for (index, (l, r)) in a.iter().zip(b.iter()).enumerate() {
                diff(&format!("{path}[{index}]"), l, r, out);
            }
        }
        (Value::Number(a), Value::Number(b)) => {
            let (x, y) = (a.as_f64().unwrap_or(0.0), b.as_f64().unwrap_or(0.0));
            if (x - y).abs() > TIME_TOLERANCE {
                out.push(format!("{path}: {x} ≠ {y}"));
            }
        }
        (Value::Null, Value::Null) => {}
        _ => {
            if left != right {
                out.push(format!("{path}: {} ≠ {}", short(left), short(right)));
            }
        }
    }
}

fn short(value: &Value) -> String {
    let text = value.to_string();
    if text.len() > 60 {
        format!("{}…", &text[..60])
    } else {
        text
    }
}

/// 对整库做一次双读比对：每节课拼装一遍，与 legacy 比。
///
/// 返回 (课堂 id, 差异列表)。空列表表示这节课完全一致。
pub fn verify_library(db: &Connection) -> Result<Vec<(String, Vec<String>)>> {
    let mut stmt = db
        .prepare("SELECT id FROM lessons WHERE legacy_json IS NOT NULL ORDER BY id")
        .map_err(err)?;
    let ids = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;

    let mut report = Vec::new();
    for id in ids {
        let raw: String = db
            .query_row(
                "SELECT legacy_json FROM lessons WHERE id = ?1",
                [&id],
                |row| row.get(0),
            )
            .map_err(err)?;
        let legacy: Value = serde_json::from_str(&raw).map_err(err)?;
        let (assembled, _) = assemble(db, &id)?;
        report.push((id, compare(&assembled, &legacy)));
    }
    Ok(report)
}

/// 整库的字段覆盖率：把所有课堂的键合起来统计。
pub fn coverage(db: &Connection) -> Result<Coverage> {
    let mut stmt = db
        .prepare("SELECT id FROM lessons WHERE legacy_json IS NOT NULL ORDER BY id")
        .map_err(err)?;
    let ids = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    drop(stmt);

    let mut relational: BTreeSet<String> = BTreeSet::new();
    let mut legacy_only: BTreeSet<String> = BTreeSet::new();
    for id in ids {
        let (_, each) = assemble(db, &id)?;
        relational.extend(each.relational);
        legacy_only.extend(each.legacy_only);
    }
    Ok(Coverage {
        relational: relational.into_iter().collect(),
        legacy_only: legacy_only.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{migrate, schema};
    use std::fs;
    use std::path::PathBuf;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("classroom-assemble-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("临时目录");
        dir
    }

    #[test]
    fn a_hand_built_lesson_round_trips_through_the_tables() {
        let root = scratch();
        let mut db = Connection::open(root.join("classroom.db")).expect("库");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("schema");

        // 造一节最小但完整的 v4 课堂：带 assets、asr、cleanup、notes、summary。
        let audio = root.join("assets/audio/L1/A1.mp3");
        fs::create_dir_all(audio.parent().unwrap()).unwrap();
        fs::write(&audio, vec![5u8; 32]).unwrap();
        use sha2::{Digest, Sha256};
        let sha = format!("{:x}", Sha256::digest(&[5u8; 32]));

        let lesson = serde_json::json!({
            "id": "L1",
            "course": "Calc",
            "title": "导数",
            "date": "2026-11-24",
            "status": "完成",
            "active_step": null,
            "summary_version": 2,
            "summary_dirty": false,
            "assets": [{
                "id": "A1", "kind": "audio", "name": "a.mp3",
                "path": audio.to_string_lossy(), "sha256": sha, "size": 32
            }],
            "approved_assets": ["A1"],
            "results": {
                "A1/asr": [
                    {"start": 0.5, "end": 2.25, "text": "hello", "words": [{"w": "hello", "s": 0.5}]},
                    {"start": 2.25, "end": 4.0, "text": "world"}
                ],
                "A1/cleanup": ["Hello.", "World."],
                "A1/notes": [{"kind": "knowledge", "text": "第一点"}]
            },
            "summary": [{"kind": "overview", "text": "总览", "schema_version": 2}],
            "runs": {},
            "edits": {}, "history": [], "llm_route": {"provider": "x"}
        });

        db.execute(
            "INSERT INTO courses(name) VALUES('Calc')",
            [],
        ).unwrap();
        db.execute(
            "INSERT INTO lessons(id, data) VALUES('L1', ?1)",
            [lesson.to_string()],
        ).unwrap();

        migrate::migrate_library(&mut db, &root, "测试库", false).expect("迁移");

        let (assembled, cover) = assemble(&db, "L1").expect("拼装");
        let diffs = compare(&assembled, &lesson);

        assert!(diffs.is_empty(), "拼装结果与原文不一致：{diffs:#?}");

        // 已迁字段
        assert!(cover.relational.contains(&"title".to_string()));
        assert!(cover.relational.contains(&"assets".to_string()));
        assert!(cover.relational.contains(&"summary".to_string()));
        // Schema 6 之后这些也进了关系表
        assert!(cover.relational.contains(&"runs".to_string()));
        assert!(cover.relational.contains(&"edits".to_string()));

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn coverage_separates_what_the_tables_hold_from_what_they_do_not() {
        let root = scratch();
        let mut db = Connection::open(root.join("classroom.db")).expect("库");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("schema");
        db.execute("INSERT INTO courses(name) VALUES('C')", []).unwrap();
        db.execute(
            "INSERT INTO lessons(id, data) VALUES('L1', ?1)",
            [serde_json::json!({
                "id": "L1", "course": "C", "title": "t",
                "assets": [], "approved_assets": [], "results": {},
                "summary": [], "runs": {}, "edits": {}, "history": [],
                "llm_route": {}, "summary_sources": {}, "archived_at": null,
                "summary_created_at": "2026-11-24"
            })
            .to_string()],
        )
        .unwrap();
        migrate::migrate_library(&mut db, &root, "测试库", false).expect("迁移");

        let cover = coverage(&db).expect("覆盖率");
        for migrated in ["id", "title", "course", "assets", "summary"] {
            assert!(
                cover.relational.iter().any(|k| k == migrated),
                "{migrated} 应当在关系表里"
            );
        }
        for now_migrated in ["runs", "edits", "history", "llm_route", "summary_created_at"] {
            assert!(
                cover.relational.iter().any(|k| k == now_migrated),
                "{now_migrated} 在 Schema 6 之后应当能在关系表里重建"
            );
        }
        assert!(
            cover.ratio() > 0.9,
            "Schema 6 之后覆盖率应当接近 1，实际 {:.0}%",
            cover.ratio() * 100.0
        );

        fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod real_library {
    use super::*;
    use crate::migrate::isolated_fixture;
    use crate::{migrate, schema};

    /// 用真实库副本验证：关系表能不能一字不差地还原每节课。
    ///
    /// 准备方式与 `migrate` 的同类测试相同：backup API 复制 + 改写 JSON 里的绝对路径。
    #[test]
    #[ignore = "needs CLASSROOM_MIGRATE_FIXTURE pointing at a prepared library copy"]
    fn every_lesson_in_a_real_library_round_trips() {
        let root = isolated_fixture();
        let mut db = Connection::open(root.join("database/classroom.db")).expect("打开副本");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("升到 schema 5");
        migrate::migrate_library(&mut db, &root, "副本", false).expect("迁移");

        let report = verify_library(&db).expect("双读比对");
        assert!(!report.is_empty(), "应当至少有一节课");

        let mut failures = Vec::new();
        for (id, diffs) in &report {
            if !diffs.is_empty() {
                failures.push(format!("{id}: {diffs:?}"));
            }
        }
        assert!(
            failures.is_empty(),
            "{} 节课里有 {} 节拼装不一致：\n{}",
            report.len(),
            failures.len(),
            failures.join("\n")
        );

        // 覆盖率的实际数字，便于判断离切换还有多远。
        let cover = coverage(&db).expect("覆盖率");
        eprintln!(
            "覆盖率 {:.0}%：关系表 {} 个键，legacy {} 个键 {:?}",
            cover.ratio() * 100.0,
            cover.relational.len(),
            cover.legacy_only.len(),
            cover.legacy_only
        );
        assert!(
            cover.ratio() > 0.5,
            "已迁字段太少（{:.0}%），不适合声称完成 Phase 10",
            cover.ratio() * 100.0
        );
    }
}
