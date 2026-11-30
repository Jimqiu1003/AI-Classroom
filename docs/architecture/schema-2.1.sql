-- ============================================================================
-- AI Classroom 2.1 — Schema Draft
-- ============================================================================
-- 状态：草案，待架构审查
-- 目标 SQLite：3.35+（需要 RETURNING、STRICT 可选、unixepoch()）
-- 命名：表名复数，列名 snake_case，时间戳默认 datetime('now')（本地时间）
--       或 unixepoch()（整数秒）。两者不混用在同一列族。
--
-- 设计原则（见 database-schema-2.1.md）：
--   1. 逻辑资产（assets）与物理对象（objects）分离
--   2. 一个对象按 SHA-256 只存一份
--   3. 历史版本只增不改
--   4. 大块二进制不进数据库
--   5. 词级时间戳等"只读不查"的数据用 JSON 列
--
-- 与任务书候选表的取舍见 database-schema-2.1.md §2 精简对照表。
-- ============================================================================

PRAGMA foreign_keys = ON;
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 5000;

-- ============================================================================
-- 1. System
-- ============================================================================

-- 每个 Library 一条记录。root_path 是它当前的实际位置；
-- volume_id 用来在盘符变化（D: → E:）时识别"还是那个盘"。
CREATE TABLE libraries (
    id            TEXT PRIMARY KEY,
    name          TEXT NOT NULL,
    root_path     TEXT NOT NULL,
    volume_id     TEXT,
    -- online   : 当前可访问
    -- offline  : 路径存在但未挂载（外置盘拔走）
    -- moved    : 路径不存在，等待用户重新定位
    -- removed  : 用户主动移除登记（对象文件不删）
    state         TEXT NOT NULL DEFAULT 'online'
                  CHECK (state IN ('online','offline','moved','removed')),
    created_at    TEXT NOT NULL DEFAULT (datetime('now')),
    last_seen_at  TEXT,
    UNIQUE (root_path)
);

CREATE INDEX libraries_state ON libraries(state);

-- 迁移历史。user_version 仍是快速判断，这张表记录"哪一步、何时、结果"。
CREATE TABLE schema_migrations (
    version     INTEGER PRIMARY KEY,
    applied_at  TEXT NOT NULL DEFAULT (datetime('now')),
    note        TEXT
);

-- 全局键值设置。不进备份的敏感项（API Key）存放在独立文件，不进这里。
CREATE TABLE app_settings (
    key         TEXT PRIMARY KEY,
    value       TEXT NOT NULL,
    updated_at  TEXT NOT NULL DEFAULT (datetime('now'))
);

-- ============================================================================
-- 2. Courses & Lessons
-- ============================================================================

CREATE TABLE courses (
    id          TEXT PRIMARY KEY,
    library_id  TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    created_at  TEXT NOT NULL DEFAULT (datetime('now')),
    UNIQUE (library_id, name)
);

CREATE INDEX courses_library ON courses(library_id);

CREATE TABLE lessons (
    id               TEXT PRIMARY KEY,           -- 沿用旧 lesson id，不重新生成
    library_id       TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
    course_id        TEXT REFERENCES courses(id) ON DELETE SET NULL,
    title            TEXT NOT NULL,
    lesson_date      TEXT,                       -- 'YYYY-MM-DD'，不强制
    -- draft / queued / running / paused / done / failed / terminated
    status           TEXT NOT NULL DEFAULT 'draft',
    active_step      TEXT,
    summary_version  INTEGER NOT NULL DEFAULT 0,
    summary_dirty    INTEGER NOT NULL DEFAULT 0
                     CHECK (summary_dirty IN (0,1)),
    -- 兼容期：迁移完成前保留原始整课 JSON，切换读取路径后置空。
    -- 不删列，直到 Contract 阶段（见 legacy-migration-2.1.md）。
    legacy_json      TEXT,
    created_at       TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at       TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX lessons_library_course ON lessons(library_id, course_id);
CREATE INDEX lessons_updated ON lessons(updated_at DESC);
CREATE INDEX lessons_status ON lessons(status);

-- 软删除：从课程库移出但保留可恢复。不设外键，因为对象文件不删。
CREATE TABLE removed_lessons (
    id          TEXT PRIMARY KEY,
    library_id  TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
    payload     TEXT NOT NULL,                   -- 恢复所需的快照
    removed_at  TEXT NOT NULL DEFAULT (datetime('now'))
);

-- ============================================================================
-- 3. Objects（物理文件）与 Assets（逻辑资产）
-- ============================================================================

-- 物理对象以内容寻址。同一份内容无论被多少课堂引用，只有一行。
CREATE TABLE objects (
    sha256      TEXT PRIMARY KEY CHECK (length(sha256) = 64),
    byte_size   INTEGER NOT NULL CHECK (byte_size >= 0),
    -- audio / document / image / transcript / artifact / other
    media_kind  TEXT NOT NULL,
    created_at  TEXT NOT NULL DEFAULT (datetime('now'))
);

-- 对象在某块磁盘上的实际位置。一个对象可以存在于多个 Library（多副本）。
-- 这也是"Library 可整目录搬走"的支撑：搬走后更新 relative_path，
-- 或者标 missing 等待重新定位。
CREATE TABLE object_locations (
    object_sha     TEXT NOT NULL REFERENCES objects(sha256) ON DELETE CASCADE,
    library_id     TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
    -- 相对 Library 根的路径，例如 objects/sha256/20/204eaa...mp3
    relative_path  TEXT NOT NULL,
    -- present / missing / corrupt
    state          TEXT NOT NULL DEFAULT 'present'
                   CHECK (state IN ('present','missing','corrupt')),
    verified_at    TEXT,
    PRIMARY KEY (object_sha, library_id)
);

CREATE INDEX object_locations_library ON object_locations(library_id, state);

-- 逻辑资产：用户看到的那份"资料"。id 沿用旧 asset_id。
CREATE TABLE assets (
    id           TEXT PRIMARY KEY,
    library_id   TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
    display_name TEXT NOT NULL,
    -- audio / pdf / pptx / docx / xlsx / image
    media_kind   TEXT NOT NULL,
    -- 指向当前版本。ON DELETE RESTRICT：对象仍被资产引用时删不掉。
    current_sha  TEXT REFERENCES objects(sha256) ON DELETE RESTRICT,
    created_at   TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX assets_library ON assets(library_id);

-- 资产的版本链。只增不改：换一份资料是新增版本，不是覆盖。
CREATE TABLE asset_versions (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    asset_id    TEXT NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
    object_sha  TEXT NOT NULL REFERENCES objects(sha256) ON DELETE RESTRICT,
    -- import / replace / transcode / recover
    reason      TEXT NOT NULL,
    note        TEXT,
    created_at  TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX asset_versions_asset ON asset_versions(asset_id, created_at DESC);

-- 课堂与资产的关联，并记录"是否已审批用于 AI 处理"。
CREATE TABLE lesson_assets (
    lesson_id  TEXT NOT NULL REFERENCES lessons(id) ON DELETE CASCADE,
    asset_id   TEXT NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
    approved   INTEGER NOT NULL DEFAULT 0 CHECK (approved IN (0,1)),
    added_at   TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (lesson_id, asset_id)
);

CREATE INDEX lesson_assets_asset ON lesson_assets(asset_id);

-- ============================================================================
-- 4. Notes（AI 笔记与人工修订）
-- ============================================================================

-- 一次生成或一次人工编辑 = 一个 revision。AI 永远不覆盖已有 revision。
CREATE TABLE note_revisions (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    lesson_id   TEXT NOT NULL REFERENCES lessons(id) ON DELETE CASCADE,
    asset_id    TEXT REFERENCES assets(id) ON DELETE SET NULL,
    -- ai / human / merged
    origin      TEXT NOT NULL CHECK (origin IN ('ai','human','merged')),
    based_on    INTEGER REFERENCES note_revisions(id) ON DELETE SET NULL,
    model_id    TEXT,
    created_at  TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX note_revisions_lesson ON note_revisions(lesson_id, created_at DESC);

-- 笔记条目。kind 对应现有的 overview/knowledge/formula/...
CREATE TABLE notes (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    revision_id  INTEGER NOT NULL REFERENCES note_revisions(id) ON DELETE CASCADE,
    ordinal      INTEGER NOT NULL DEFAULT 0,
    kind         TEXT NOT NULL,
    source_ref   TEXT,                           -- 旧 JSON 的 source 索引
    text         TEXT NOT NULL
);

CREATE INDEX notes_revision ON notes(revision_id, ordinal);

-- 课堂总览（旧 summary）。每条是一个 topic。
CREATE TABLE lesson_summaries (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    lesson_id      TEXT NOT NULL REFERENCES lessons(id) ON DELETE CASCADE,
    revision       INTEGER NOT NULL,
    ordinal        INTEGER NOT NULL DEFAULT 0,
    kind           TEXT NOT NULL,
    topic          TEXT,
    text           TEXT NOT NULL,
    schema_version INTEGER NOT NULL DEFAULT 2,
    sources_json   TEXT                          -- 旧 sources 数组
);

CREATE INDEX lesson_summaries_lesson ON lesson_summaries(lesson_id, revision);

-- ============================================================================
-- 5. Transcript（转录、说话人）
-- ============================================================================

CREATE TABLE transcript_revisions (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    lesson_id   TEXT NOT NULL REFERENCES lessons(id) ON DELETE CASCADE,
    asset_id    TEXT NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
    engine      TEXT,                            -- qwen / whisper / ...
    model_id    TEXT,
    created_at  TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX transcript_revisions_asset ON transcript_revisions(asset_id, created_at DESC);

-- 时间轴统一用毫秒整数，基于原始音频。
CREATE TABLE transcript_segments (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    revision_id  INTEGER NOT NULL REFERENCES transcript_revisions(id) ON DELETE CASCADE,
    ordinal      INTEGER NOT NULL,
    start_ms     INTEGER NOT NULL CHECK (start_ms >= 0),
    end_ms       INTEGER NOT NULL CHECK (end_ms >= start_ms),
    text         TEXT NOT NULL,
    -- 旧 cleanup 数组，与 segment 一一对应
    clean_text   TEXT,
    -- 词级时间戳：只读不查，放 JSON。
    -- 单节课实测 193 段、每段几十个词；拆表会让这张表上到数千行而永不被单独查询。
    words_json   TEXT
);

CREATE INDEX transcript_segments_revision ON transcript_segments(revision_id, start_ms);

CREATE TABLE speaker_segments (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    revision_id  INTEGER NOT NULL REFERENCES transcript_revisions(id) ON DELETE CASCADE,
    ordinal      INTEGER NOT NULL,
    start_ms     INTEGER NOT NULL CHECK (start_ms >= 0),
    end_ms       INTEGER NOT NULL CHECK (end_ms >= start_ms),
    speaker      TEXT NOT NULL
);

CREATE INDEX speaker_segments_revision ON speaker_segments(revision_id, start_ms);

-- 旧 verify 结果：结构与双人复核，整体存 JSON。
CREATE TABLE stage_results (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    lesson_id    TEXT NOT NULL REFERENCES lessons(id) ON DELETE CASCADE,
    asset_id     TEXT REFERENCES assets(id) ON DELETE SET NULL,
    stage        TEXT NOT NULL,                  -- asr/cleanup/notes/speakers/verify/vision
    result_json  TEXT,
    created_at   TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX stage_results_lesson ON stage_results(lesson_id, stage);

-- ============================================================================
-- 6. Artifacts
-- ============================================================================

CREATE TABLE artifacts (
    id          TEXT PRIMARY KEY,                -- 内容 hash（沿用 publish_artifact 的返回值）
    library_id  TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
    kind        TEXT NOT NULL,
    object_sha  TEXT NOT NULL REFERENCES objects(sha256) ON DELETE RESTRICT,
    created_at  TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX artifacts_library ON artifacts(library_id);

CREATE TABLE artifact_refs (
    artifact_id  TEXT NOT NULL REFERENCES artifacts(id) ON DELETE CASCADE,
    lesson_id    TEXT NOT NULL REFERENCES lessons(id) ON DELETE CASCADE,
    role         TEXT,                           -- notes / summary / vision
    PRIMARY KEY (artifact_id, lesson_id)
);

CREATE INDEX artifact_refs_lesson ON artifact_refs(lesson_id);

-- ============================================================================
-- 7. Workflow
-- ============================================================================

CREATE TABLE jobs (
    id           TEXT PRIMARY KEY,
    lesson_id    TEXT NOT NULL REFERENCES lessons(id) ON DELETE CASCADE,
    state        TEXT NOT NULL DEFAULT 'queued',
    priority     INTEGER NOT NULL DEFAULT 1 CHECK (priority BETWEEN 0 AND 3),
    queued_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    started_at   TEXT,
    finished_at  TEXT
);

CREATE INDEX jobs_lesson ON jobs(lesson_id);
CREATE INDEX jobs_queue ON jobs(state, priority DESC, queued_at);

-- 一次物理执行 = 一行。旧 cloud_requests 与本地尝试都落在这里。
CREATE TABLE stage_attempts (
    id             TEXT PRIMARY KEY,
    job_id         TEXT REFERENCES jobs(id) ON DELETE CASCADE,
    lesson_id      TEXT NOT NULL REFERENCES lessons(id) ON DELETE CASCADE,
    asset_id       TEXT REFERENCES assets(id) ON DELETE SET NULL,
    stage          TEXT NOT NULL,
    attempt_no     INTEGER NOT NULL DEFAULT 1,
    -- succeeded / failed / paused / unknown
    state          TEXT NOT NULL,
    error_class    TEXT,
    error_http     INTEGER,
    provider       TEXT,
    model_id       TEXT,
    model_revision TEXT,
    duration_ms    INTEGER,
    source_sha     TEXT,
    request_fingerprint TEXT,
    started_at     TEXT,
    finished_at    TEXT
);

CREATE INDEX stage_attempts_lesson ON stage_attempts(lesson_id, stage, started_at DESC);
CREATE INDEX stage_attempts_open ON stage_attempts(state, started_at);

-- 文件发布/删除的进行中记录。崩溃后据此清理 .partial 与孤儿对象。
CREATE TABLE storage_operations (
    id          TEXT PRIMARY KEY,
    -- publish / delete / transcode / gc / migrate
    kind        TEXT NOT NULL,
    target      TEXT,
    -- pending / committed / aborted
    state       TEXT NOT NULL DEFAULT 'pending',
    detail      TEXT,
    created_at  TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at  TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX storage_operations_state ON storage_operations(state, created_at);

-- ============================================================================
-- 8. Model Management
-- ============================================================================

-- 已知模型（可下载的目录）。多版本共存靠 (id, revision) 复合主键。
CREATE TABLE model_catalog (
    id            TEXT NOT NULL,
    revision      TEXT NOT NULL,
    role          TEXT NOT NULL,                 -- asr/diarize/align/llm/vision/embed
    display_name  TEXT,
    byte_size     INTEGER,
    sha256        TEXT,
    source_url    TEXT,
    runtime_hint  TEXT,
    PRIMARY KEY (id, revision)
);

-- 本机安装状态。state 是状态机，不是布尔：
--   declared → downloading → installed → verified → ready
--   任一环节失败 → failed（可从 verified 之前重试）
CREATE TABLE model_installations (
    id            TEXT NOT NULL,
    revision      TEXT NOT NULL,
    state         TEXT NOT NULL DEFAULT 'declared'
                  CHECK (state IN ('declared','downloading','installed',
                                   'verified','ready','failed')),
    root_path     TEXT,
    error         TEXT,
    installed_at  TEXT,
    verified_at   TEXT,
    ready_at      TEXT,
    PRIMARY KEY (id, revision),
    FOREIGN KEY (id, revision) REFERENCES model_catalog(id, revision)
                  ON DELETE CASCADE
);

CREATE INDEX model_installations_state ON model_installations(state);

-- 使用租约。正在跑的任务持有租约，卸载必须等全部释放。
CREATE TABLE model_usage_refs (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    model_id       TEXT NOT NULL,
    model_revision TEXT NOT NULL,
    holder         TEXT NOT NULL,                -- job id 或 lesson id
    acquired_at    TEXT NOT NULL DEFAULT (datetime('now')),
    released_at    TEXT,
    FOREIGN KEY (model_id, model_revision)
        REFERENCES model_installations(id, revision) ON DELETE CASCADE
);

CREATE INDEX model_usage_open ON model_usage_refs(holder, released_at);

-- ============================================================================
-- 9. Backup
-- ============================================================================

CREATE TABLE backup_sets (
    id            TEXT PRIMARY KEY,
    library_id    TEXT REFERENCES libraries(id) ON DELETE SET NULL,
    path          TEXT NOT NULL,
    -- full / incremental
    scope         TEXT NOT NULL DEFAULT 'full',
    -- building / verified / corrupt / deleted
    state         TEXT NOT NULL DEFAULT 'building',
    manifest_json TEXT,
    byte_size     INTEGER,
    created_at    TEXT NOT NULL DEFAULT (datetime('now')),
    verified_at   TEXT
);

CREATE INDEX backup_sets_library ON backup_sets(library_id, created_at DESC);

CREATE TABLE backup_objects (
    backup_id   TEXT NOT NULL REFERENCES backup_sets(id) ON DELETE CASCADE,
    object_sha  TEXT NOT NULL,
    byte_size   INTEGER,
    PRIMARY KEY (backup_id, object_sha)
);

-- ============================================================================
-- 10. Full-text search
-- ============================================================================

-- 笔记全文检索。内容由触发器同步，见 database-schema-2.1.md §FTS。
CREATE VIRTUAL TABLE notes_fts USING fts5(
    text,
    content='notes',
    content_rowid='id',
    tokenize='unicode61 remove_diacritics 2'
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

CREATE VIRTUAL TABLE transcript_fts USING fts5(
    text,
    content='transcript_segments',
    content_rowid='id',
    tokenize='unicode61 remove_diacritics 2'
);

CREATE TRIGGER transcript_fts_insert AFTER INSERT ON transcript_segments BEGIN
    INSERT INTO transcript_fts(rowid, text) VALUES (new.id, new.text);
END;

CREATE TRIGGER transcript_fts_delete AFTER DELETE ON transcript_segments BEGIN
    INSERT INTO transcript_fts(transcript_fts, rowid, text)
        VALUES ('delete', old.id, old.text);
END;

-- ============================================================================
-- 11. 初始化数据
-- ============================================================================

INSERT OR IGNORE INTO schema_migrations(version, note)
    VALUES (1, 'schema 2.1 initial');

INSERT OR IGNORE INTO app_settings(key, value) VALUES
    ('schema.family', '2.1'),
    -- 存储布局版本：与 user_version 不同轴。见 storage-versioning-2.1.md §3.3。
    -- 布局变化时必须同时递增 user_version，否则旧程序会静默读到空目录。
    ('storage.layout_version', '1'),
    ('storage.gc.enabled', 'false'),
    ('storage.gc.dry_run', 'true'),
    ('storage.archive.enabled', 'false'),
    ('backup.keep_points', '5');
