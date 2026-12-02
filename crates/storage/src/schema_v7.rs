//! Schema 7：把 `removed_lessons` 纳入 library 归属，并记录两处**故意不改**的表。
//!
//! # `removed_lessons` 为什么只加列
//!
//! 目标结构是 `(id, library_id, payload, removed_at)`，现状是 `(id, data, removed_at)`。
//! `data` → `payload` 只是改名，风险大于收益：`library_backup.rs` 有两处 SQL 直接
//! 读写这一列，改名的唯一效果是让备份在升级瞬间出错。
//!
//! 缺的 `library_id` 是真缺口——它让「这个库里删了哪些课」可以按库查询，而不是
//! 全库混在一起。加一列 `ALTER TABLE ADD COLUMN` 就能补上，不动既有列。
//!
//! # `jobs` 为什么不重建
//!
//! Schema 5 定义的新 `jobs` 有七列（`id` / `lesson_id` / `state` / `priority` /
//! `queued_at` / `started_at` / `finished_at`），现状只有一列 `lesson`。
//!
//! 但翻代码会发现 `jobs` 被 **21 处**引用，而且 `main.rs` 的课堂列表查询直接 join 它：
//!
//! ```sql
//! SELECT data, EXISTS(SELECT 1 FROM jobs WHERE lesson = lessons.id), ...
//! FROM lessons ORDER BY rowid DESC
//! ```
//!
//! 更重要的是：它现在**只是一个「待处理」标记表**。真正的工作流状态在
//! `lessons.status` / `lessons.active_step`，每次执行的记录在 `stage_attempts`。
//! `priority` 在 `job_queue_order`。
//!
//! 也就是说，新 `jobs` 想表达的东西，已经分别落在三处了。重建它要把 21 处调用
//! 全部改掉，收益只是「表结构看起来统一」——这是外观，不是能力。
//!
//! **决定：保留现状。** 如果将来需要 `jobs` 承担真正的任务状态（比如一个课堂同时
//! 排队多个不同 stage），那时再重建，并且应该同时把 `lessons.status` 收敛进去，
//! 而不是留下两套状态。
//!
//! # `artifacts` 为什么没迁
//!
//! 表定义里 `object_sha TEXT NOT NULL REFERENCES objects(sha256)`，但 artifact 是
//! `derived/artifacts/<hash>.json` —— 一个 JSON 文件，**不是媒体对象**，
//! `objects` 表里不会有它的行。这条外键在语义上就不成立。
//!
//! 要用这张表，得先决定 artifact 到底算不算 object：算，就该进 `objects/`；
//! 不算，`object_sha` 就该改成 `path`。两种都要改 schema，都不该顺手做。

/// `removed_lessons` 新增的列。
pub const REMOVED_LESSON_COLUMNS_V7: &[(&str, &str)] = &[("library_id", "TEXT")];

/// 表名 → 为什么不按 Schema 5 的目标结构重建。
///
/// 这份清单同时被审计文档引用，避免"没做"和"决定不做"混为一谈。
#[allow(dead_code)] // 文档性常量：没有运行时读者，删掉等于抹掉这段决策理由
pub const DEFERRED_TABLES: &[(&str, &str)] = &[
    (
        "jobs",
        "被 21 处引用；其职责已由 lessons.status / stage_attempts / job_queue_order 分担，\
         重建只改外观不改能力",
    ),
    // `artifacts` 曾经在这张清单里：`object_sha NOT NULL REFERENCES objects` 对
    // `derived/artifacts/<hash>.json` 不成立。Schema 8 重建了它——`source_sha` 可选、
    // 加 `path`，见 `schema_v8.rs`。
];
