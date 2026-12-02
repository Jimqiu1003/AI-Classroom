//! Schema 10：把两个 FTS5 索引换成能切中文的分词器。
//!
//! # 原来的问题
//!
//! `unicode61` 按 Unicode 的词边界切词。中文正文里没有空格，一整句因此成为
//! **一个 token**：「今天老师讲到旋转体的体积」是一个词，搜「老师」命中 0。
//! 这不是准确率问题，是这个索引对中文完全不可用。
//!
//! 实测（真实课堂库，260 条笔记 / 654 段转录）：搜 `We` 命中 192 条，搜「老师」
//! 命中 0。
//!
//! # 为什么是 trigram
//!
//! - 不需要词典，也不需要分词服务，跨语言一致：中文、英文、日文都切成三字符
//!   滑窗。
//! - 匹配子串而不是词边界，所以「旋转」能命中「旋转体」。
//! - 代价是**查询至少三个字符**：两字符和单字符查询必须由 `LIKE` 兜底
//!   （见 `search.rs`），这是分词器的测量事实，不是设计选择。
//!
//! 其余方案（`porter`、`simple`、外部分词再加 `unicode61`）要么不切中文，要么
//! 需要把分词结果写进内容表，而内容表是用户数据的权威副本——为了搜索去改它，
//! 代价和风险都不在这个数量级。
//!
//! # 为什么要重建而不是 ALTER
//!
//! FTS5 的分词器写在建表语句里，改它只能重建。内容是外部内容表
//! （`content='notes'`），所以用 `rebuild` 从源表重新灌数据，不需要在迁移里
//! 复制一遍文本。重建是幂等的：重复执行两次得到同一份索引。

/// 重建两个索引。先 DROP 再 CREATE，然后从内容表灌数据。
///
/// `rebuild` 命令让 FTS5 自己读 `content=` 指向的表，所以这里没有一行是搬运
/// 文本的 SQL——搬运会在大库上把迁移变成一次全表复制。
pub const REBUILD_FTS_SCHEMA: &str = "
    DROP TRIGGER IF EXISTS notes_fts_insert;
    DROP TRIGGER IF EXISTS notes_fts_delete;
    DROP TRIGGER IF EXISTS notes_fts_update;
    DROP TRIGGER IF EXISTS transcript_fts_insert;
    DROP TRIGGER IF EXISTS transcript_fts_delete;
    DROP TRIGGER IF EXISTS transcript_fts_update;
    DROP TABLE IF EXISTS notes_fts;
    DROP TABLE IF EXISTS transcript_fts;

    CREATE VIRTUAL TABLE notes_fts USING fts5(
        text,
        content='notes',
        content_rowid='id',
        tokenize='trigram'
    );
    CREATE VIRTUAL TABLE transcript_fts USING fts5(
        text,
        content='transcript_segments',
        content_rowid='id',
        tokenize='trigram'
    );

    CREATE TRIGGER notes_fts_insert AFTER INSERT ON notes BEGIN
        INSERT INTO notes_fts(rowid, text) VALUES (new.id, new.text);
    END;
    CREATE TRIGGER notes_fts_delete AFTER DELETE ON notes BEGIN
        INSERT INTO notes_fts(notes_fts, rowid, text) VALUES ('delete', old.id, old.text);
    END;
    CREATE TRIGGER notes_fts_update AFTER UPDATE ON notes BEGIN
        INSERT INTO notes_fts(notes_fts, rowid, text) VALUES ('delete', old.id, old.text);
        INSERT INTO notes_fts(rowid, text) VALUES (new.id, new.text);
    END;

    CREATE TRIGGER transcript_fts_insert AFTER INSERT ON transcript_segments BEGIN
        INSERT INTO transcript_fts(rowid, text) VALUES (new.id, new.text);
    END;
    CREATE TRIGGER transcript_fts_delete AFTER DELETE ON transcript_segments BEGIN
        INSERT INTO transcript_fts(transcript_fts, rowid, text)
            VALUES ('delete', old.id, old.text);
    END;
    CREATE TRIGGER transcript_fts_update AFTER UPDATE ON transcript_segments BEGIN
        INSERT INTO transcript_fts(transcript_fts, rowid, text)
            VALUES ('delete', old.id, old.text);
        INSERT INTO transcript_fts(rowid, text) VALUES (new.id, new.text);
    END;

    -- Contentless-from-source tables start EMPTY: `content='notes'` tells FTS5
    -- where the text lives, it does not read it. Without these two lines the new
    -- index is a correct, empty index, and every search quietly returns nothing
    -- while the old rows sit in the content table. The unit tests did not catch
    -- this because they insert rows *after* the schema exists, so the triggers
    -- populated the index; only a migrated library has pre-existing rows.
    INSERT INTO notes_fts(notes_fts) VALUES('rebuild');
    INSERT INTO transcript_fts(transcript_fts) VALUES('rebuild');
";
