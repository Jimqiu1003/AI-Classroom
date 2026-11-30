//! Schema 6：把 Phase 10 比对暴露出来的缺口补上。
//!
//! Phase 10 的双读比对给出一个具体数字：19 个顶层键里，关系表只装得下 11 个，
//! 覆盖率 58%。这个模块补的是剩下 8 个键的容器，目标是把覆盖率推到 100%，
//! 从而让读取路径有切换的可能。
//!
//! # 为什么是加列，不是建表
//!
//! `edits` 与 `history` 的结构由前端决定，会随功能演化；当前 4 节课里它们都是空的
//! （`{}` 与 `[]`）。给还没有形状的数据建表，等于猜一个 schema 然后被它绑住。
//! 先存 JSON，等它们真的长出稳定结构再拆表，代价小得多。
//!
//! `llm_route` / `summary_sources` 是小的扁平对象，同理。
//!
//! # 为什么 `stage_results` 不加列
//!
//! v5 已经建好了 `stage_results(lesson_id, asset_id, stage, result_json)`，
//! `verify` 与 `vision` 正好各占一行：前者是对象，后者是数组，都塞进 `result_json`。
//! 那张表此前是空的，本轮开始用它。
//!
//! # 为什么用列定义表而不是一段 SQL
//!
//! `ALTER TABLE ADD COLUMN` 在 SQLite 里没有 `IF NOT EXISTS`，重复执行直接报错。
//! 把列定义写成数组，迁移代码就能「先查 `PRAGMA table_info` 再决定加不加」，
//! 从而保持可重入——这是整个迁移路线的基本要求。

/// `lessons` 新增的列。
///
/// | 列 | 对应 JSON 键 | 形状 |
/// |---|---|---|
/// | `archived_at` | `archived_at` | 字符串或 NULL |
/// | `llm_route_json` | `llm_route` | `{model, provider, reuse_console}` |
/// | `summary_created_at` | `summary_created_at` | `'YYYY-MM-DD HH:MM:SS'` |
/// | `summary_sources_json` | `summary_sources` | `{asset_id: …}`，实测最多 8 个键 |
/// | `edits_json` | `edits` | 对象，当前为空 |
/// | `history_json` | `history` | 数组，当前为空 |
pub const LESSON_COLUMNS_V6: &[(&str, &str)] = &[
    ("archived_at", "TEXT"),
    ("llm_route_json", "TEXT"),
    ("summary_created_at", "TEXT"),
    ("summary_sources_json", "TEXT"),
    ("edits_json", "TEXT"),
    ("history_json", "TEXT"),
];

/// `lesson_assets` 新增的列。
///
/// `ordinal` 解决 Q28：`assets` 在 JSON 里是有序数组，用户看到的就是导入顺序。
/// 没有它，`JOIN` 返回什么顺序就存什么顺序，切换到关系读取后资料列表会乱。
pub const LESSON_ASSET_COLUMNS_V6: &[(&str, &str)] =
    &[("ordinal", "INTEGER NOT NULL DEFAULT 0")];

/// `stage_attempts` 新增的列。
///
/// `runs` 的每个值有五个字段，v5 只存了其中两个半：
///
/// ```json
/// {
///   "asr": "qwen",
///   "duration_ms": 34297,
///   "llm": {"model": "…", "provider": "…", "reuse_console": false},
///   "source_sha256": "…",
///   "worker_version": "1.0.0"
/// }
/// ```
///
/// `duration_ms` 与 `source_sha256` 在 v5 已有；剩下三个补在这里。
/// `llm` 在数据里既可能是对象也可能是字符串（不同版本的 worker 写法不同），
/// 所以整体存 JSON 而不是拆成三列。
pub const STAGE_ATTEMPT_COLUMNS_V6: &[(&str, &str)] = &[
    ("asr", "TEXT"),
    ("worker_version", "TEXT"),
    ("llm_json", "TEXT"),
];

/// 需要加 `ordinal` 的表。
///
/// 迁移时按 `assets` 数组在 JSON 里的位置写入，`ORDER BY ordinal` 即可复原。
pub const ORDINAL_TABLE: &str = "lesson_assets";

/// `stage_results` 里需要落库的 stage 名。
///
/// 它们不进 `transcript_segments` 或 `notes`，而是整块塞进 `result_json`。
pub const WHOLE_RESULT_STAGES: &[&str] = &["verify", "vision"];
