//! Schema 8：把 `artifacts` 表从自相矛盾改成能用的形状。
//!
//! # 原来的定义错在哪
//!
//! ```sql
//! object_sha TEXT NOT NULL REFERENCES objects(sha256) ON DELETE RESTRICT
//! ```
//!
//! 但产物是 `derived/artifacts/<hash>.json`——`publish_artifact` 把 JSON 序列化、
//! 取内容 hash、写到 `derived/` 下，**不碰 `objects/`**。`objects` 表里永远不会有
//! 这一行，所以这条外键一旦真的被写入就会拒绝，而 NOT NULL 又让"没有对应对象"
//! 的产物（比如纯文本生成的笔记）根本插不进去。
//!
//! 一条永远无法满足的约束看起来像约束，实际上是"这张表不能用"。
//!
//! # 改成什么
//!
//! - `source_sha`：产物**可能**由某个素材派生，记下来就能追问"这份笔记是哪段音频
//!   生成的"。可选，允许 NULL，外键用 `ON DELETE SET NULL`——素材被回收后产物本身
//!   仍然有意义，不该跟着消失。
//! - `path`：产物文件相对库根的位置。`derived/artifacts/<hash>.json`，由
//!   `publish_artifact` 决定，记下来是为了让恢复和 GC 不必重新推导规则。
//!
//! # 为什么重建而不是 ALTER
//!
//! SQLite 没有 `DROP CONSTRAINT`。要同时去掉 NOT NULL 和那个外键，只能建新表、
//! 搬数据、删旧表、改名。这张表在任何库上都是空的（产物一直是文件，从没进过库），
//! 所以这一步没有数据风险；但代码仍然先搬再删，不是直接 DROP——万一某个库真有行，
//! 丢掉的会是用户的产物索引。

/// 重建后的 `artifacts` 表。
pub const ARTIFACTS_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS artifacts_v8 (
        id          TEXT PRIMARY KEY,
        library_id  TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
        kind        TEXT NOT NULL,
        -- 由哪个素材派生；纯文本产物为 NULL。素材被回收时置空，产物保留。
        source_sha  TEXT REFERENCES objects(sha256) ON DELETE SET NULL,
        -- 相对库根：derived/artifacts/<hash>.json
        path        TEXT,
        created_at  TEXT NOT NULL DEFAULT (datetime('now'))
    );
";

/// 是否是"旧形状"——有 `object_sha` 列。
///
/// 用**列**而不是表名判断重建是否已完成：中途崩溃时表可能是空的但已经建好，
/// 看列才分得清"还没开始"和"已经搬完"。
pub const LEGACY_COLUMN: &str = "object_sha";
