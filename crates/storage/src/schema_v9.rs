//! Schema 9：给云端请求账本补上「这钱花在哪节课上」。
//!
//! # 缺口
//!
//! `cloud_requests` 从 v4 起记了 stage / provider / model / fingerprint / 状态机，
//! 但没有 `lesson_id`。后果很具体：
//!
//! - 用户看到一条「状态未知，可能已计费」的记录，看不出是哪节课的；
//! - 按课堂排查「为什么这节卡住了」时，云端请求这条线索接不上，只能翻
//!   `stage_attempts`（而它当时只由历史迁移写入，运行时不写）；
//! - 诊断报告无法把一节课的本地执行与云端花费放在一起看。
//!
//! `request_fingerprint` 是单向 hash，不能反查课堂。
//!
//! # 为什么是软引用而不是外键
//!
//! SQLite 不支持 `ALTER TABLE ... ADD CONSTRAINT`。要加真外键就得重建这张表，
//! 而它是账本——迁移期间崩溃的代价比缺一条外键大得多。
//!
//! 更重要的是语义：**账本必须比课堂活得久**。课堂被删除后，那次花费仍然发生过，
//! 记录不该跟着消失。`ON DELETE SET NULL` 与「保留悬空 id」在这一点上等价，
//! 而后者不需要重建表。所以这里是软引用，注释写明，不假装它是外键。
//!
//! `asset_id` 同理：一节课可以有多份素材，费用归属到具体那一份才有意义。
//!
//! # 历史行
//!
//! 已有的行两列都是 NULL。它们当初就没记课堂信息，补不出来——把 NULL 读成
//! 「属于某一节课」是编造。诊断报告会把这些行单独列成「未归属」。

/// `cloud_requests` 在 Schema 9 新增的列。
pub const CLOUD_REQUEST_COLUMNS_V9: &[(&str, &str)] = &[("lesson_id", "TEXT"), ("asset_id", "TEXT")];

/// 按课堂查账本的索引。诊断报告与「这节花了多少钱」都走它。
pub const CLOUD_REQUEST_INDEX_V9: &str =
    "CREATE INDEX IF NOT EXISTS cloud_requests_lesson ON cloud_requests(lesson_id, sent_at);";
