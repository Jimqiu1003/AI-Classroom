# Database Schema 2.1

- **状态**：已定稿（Q1 / Q5 于 2026-11-29 确认）
- **SQL 草案**：[`schema-2.1.sql`](./schema-2.1.sql)（已在隔离库验证，见 §9）
- **上游**：[`ADR-Storage-2.1.md`](./ADR-Storage-2.1.md)
- **基线**：`main@9127e5a`，实测 SQLite 3.49.1

---

## 1. 设计原则

从审计事实（见 ADR §1）推导出六条：

| # | 原则 | 来由 |
|---|---|---|
| 1 | 逻辑资产（`assets`）与物理对象（`objects`）分离 | 一个资产可以有多个版本，一个对象可以被多个资产共享 |
| 2 | 一个对象按 SHA-256 只存一份 | 实测重复 175 MB / 514 MB |
| 3 | 历史版本只增不改 | 人工修订不能被 AI 覆盖 |
| 4 | 大块二进制不进数据库 | 单节课 ASR 有 193 段，录音 89 MB |
| 5 | 「只读不查」的结构用 JSON 列 | 词级时间戳永远随 segment 一起读，从不单独查询 |
| 6 | 不删列，只加列 | Expand → Contract，旧程序仍可读 |

## 2. 与任务书候选表的精简对照

任务书列出约 48 张候选表，并明确要求"检查重复字段、过度拆分和不合理关系"。最终落为 **28 张**。

### 被合并的表

| 候选表 | 处理 | 理由 |
|---|---|---|
| `library_locations` | 并入 `libraries.root_path` | 一个 Library 只有一个根目录；多位置是 `object_locations` 的职责 |
| `library_meta` | 并入 `libraries` | 元数据只有 name / volume / state 三列，不值得独立表 |
| `lesson_archives` | 并入 `removed_lessons`（已有） | 归档与"移出课程库"是同一件事，靠 `lessons.status` 区分 |
| `object_refs` | 删除 | 引用关系已由 `asset_versions` 与 `artifact_refs` 表达，再加一层是重复 |
| `artifact_versions` | 删除 | artifact 主键就是内容 hash，天然不可变，版本由 hash 体现 |
| `artifact_provenance` | 并入 `stage_attempts` | "谁在什么模型下生成了它"已经在 attempt 里 |
| `note_documents` | 并入 `note_revisions` | 一次生成 = 一个 revision，没有更外层的"文档"概念 |
| `note_blocks` | 并入 `notes` | `notes` 的行已经是最小可编辑单元 |
| `note_evidence` | 并入 `notes.source_ref` | 证据就是一个来源索引 |
| `speakers` | 删除 | 现有数据里 speaker 只是 `SPEAKER_00` 这样的字符串，没有独立属性 |
| `speaker_assignments` | 并入 `speaker_segments.speaker` | 同上 |
| `documents` / `document_pages` | 展开到 `assets` + `objects` + `artifacts` | 页面渲染结果是 artifact，不需要专门表 |
| `images` / `image_analysis` | 展开到 `assets` + `stage_results` | vision 输出本来就是一整块 JSON |
| `extracted_content` | 并入 `stage_results` | 抽取结果同样是 stage 产物 |
| `workflow_runs` / `workflow_stages` | 合并为 `stage_attempts` | **[事实]** 现有 `jobs` 表只有 1 列，实现里没有 run 级概念，凭空造两层会与代码脱节 |
| `checkpoints` | 并入 `stage_attempts` + `cache.rs` 的 stage cache | 现有 checkpoint 是缓存 key，不是独立实体 |
| `model_revisions` | 并入 `model_catalog` | 复合主键 `(id, revision)` 已表达多版本 |
| `model_jobs` | 并入 `storage_operations` | 下载也是存储操作 |
| `backup_manifests` | 并入 `backup_sets.manifest_json` | Manifest 是备份的属性，不是独立实体 |
| `restore_operations` | 并入 `storage_operations` | 恢复也是存储操作 |
| `backup_object_refs` | 改名 `backup_objects` | 更短，语义相同 |

### 暂缓的表

| 候选表 | 为何暂缓 |
|---|---|
| `lesson_tags` | 当前没有标签需求；等真要做再加，加表是低风险操作 |
| `model_files` | 现在一个模型一个目录，多文件清单尚未出现 |
| `archive_records` | 归档策略未定（Q6）；定了再加 |
| `object_refs` 的独立计数表 | 引用计数改为查询时计算，避免计数器与真实引用不一致 |

### 新增的表（任务书未列但必需）

| 表 | 为什么必须有 |
|---|---|
| `lesson_summaries` | **[事实]** 单节课 JSON 里有 27 条 `summary`，每项有 `kind/topic/text/sources`，需要按 kind 查询 |
| `stage_results` | **[事实]** `verify`（`{alternatives, status}`）与 `vision`（`{native, page, preview, text}`）是无固定 schema 的 JSON 块，塞进任何结构化表都会别扭 |
| `notes_fts` / `transcript_fts` | 全文检索，SQLite FTS5 影子表 |

**28 张业务表的完整清单**（实测建库结果）：

```
System      libraries, schema_migrations, app_settings
Content     courses, lessons, removed_lessons
Objects     objects, object_locations, assets, asset_versions, lesson_assets
Notes       note_revisions, notes, lesson_summaries
Transcript  transcript_revisions, transcript_segments, speaker_segments, stage_results
Artifacts   artifacts, artifact_refs
Workflow    jobs, stage_attempts, storage_operations
Model       model_catalog, model_installations, model_usage_refs
Backup      backup_sets, backup_objects
FTS         notes_fts, transcript_fts
```

## 3. ER Diagram

```mermaid
erDiagram
    libraries ||--o{ courses : "contains"
    libraries ||--o{ lessons : "contains"
    libraries ||--o{ assets : "contains"
    libraries ||--o{ object_locations : "stores"
    libraries ||--o{ artifacts : "contains"
    libraries ||--o{ backup_sets : "backed up as"

    courses ||--o{ lessons : "groups"

    lessons ||--o{ lesson_assets : "uses"
    lessons ||--o{ note_revisions : "has"
    lessons ||--o{ lesson_summaries : "summarized by"
    lessons ||--o{ transcript_revisions : "transcribed by"
    lessons ||--o{ stage_results : "produces"
    lessons ||--o{ stage_attempts : "attempts"
    lessons ||--o{ jobs : "queued as"
    lessons ||--o{ artifact_refs : "references"
    lessons ||--o{ removed_lessons : "soft deleted"

    assets ||--o{ lesson_assets : "linked to"
    assets ||--o{ asset_versions : "versioned as"
    assets ||--o{ transcript_revisions : "transcribed in"

    objects ||--o{ object_locations : "located at"
    objects ||--o{ asset_versions : "materializes"
    objects ||--o{ artifacts : "materializes"

    note_revisions ||--o{ notes : "contains"
    note_revisions ||--o{ note_revisions : "based on"

    transcript_revisions ||--o{ transcript_segments : "segments"
    transcript_revisions ||--o{ speaker_segments : "speakers"

    artifacts ||--o{ artifact_refs : "referenced by"

    jobs ||--o{ stage_attempts : "executes"

    model_catalog ||--o{ model_installations : "installed as"
    model_installations ||--o{ model_usage_refs : "leased by"

    backup_sets ||--o{ backup_objects : "contains"
```

## 4. 关键设计决策

### 4.1 为什么 `objects` 与 `assets` 分开

```
objects          物理事实：磁盘上有这份字节，hash 是多少
assets           逻辑事实：用户认为这是一份"资料"，叫什么名字
asset_versions   两者之间的桥：这份资料的第 N 版对应哪份字节
```

如果不分：
- 同一份录音被两节课导入 → 要么存两份（浪费），要么用同一 id（一节课改名另一节跟着变）

**[事实]** 现有 lesson JSON 的 `assets[].sha256` 已经记录了 hash，但没有变动力的依据——因为文件名是 `asset_id` 而不是 hash。分成两层之后，`assets.id` 保持稳定（沿用旧值），`objects.sha256` 天然去重。

### 4.2 为什么 `words_json` 用 JSON 列

**[事实]** 单节课实测：`asr` 193 段，每段带 `words` 数组。

如果拆成 `transcript_words` 表：

| 维度 | 拆表 | JSON 列 |
|---|---|---|
| 行数 | 数千行 | 193 行 |
| 写入 | 数千次 INSERT | 193 次 |
| 查询 | 需要 JOIN 才能拿到一段的文本 | 一次读取 |
| 单独查词 | 可能 | 不能 |

**没有一个场景需要"只查词不查段"**。词级时间戳只在渲染高亮时用到，那时整段已经在手上了。

结论：JSON 列。这与"原则 5"一致。

### 4.3 为什么 `stage_attempts` 只有一层

任务书候选有 `workflow_runs` → `workflow_stages` → `stage_attempts` 三层。

**[事实]** 现有实现的 `jobs` 表只有 `lesson TEXT PRIMARY KEY` 一列，`workflow.rs` 里的 stage 概念是**课程内的步骤**，不是持久化实体。

造三层会带来：一个 lesson 一个 run，一个 run 六个 stage，每个 stage 若干 attempt —— 但代码里根本没有 run 这个对象。

结论：一层 `stage_attempts`，`lesson_id` + `stage` + `attempt_no` 足以定位。将来真需要 run 级重跑，再加 `run_id` 列即可（加列是兼容的）。

### 4.4 为什么模型状态是状态机而不是布尔

`model_installations.state` 的五态对应真实失败点：

```
declared     已在目录里登记，但还没下载
downloading  下载中（断点续传依赖这个状态）
installed    文件就位，尚未校验
verified     SHA-256 校验通过
ready        实际加载成功（跑过一次推理）
failed       任一环节失败
```

**装好 ≠ 可用**。任务书特别要求区分 `Installed ≠ Ready ≠ Runtime Tested`，这五态就是它的落地。

## 5. 每张表的职责与保留规则

| 表 | 职责 | 保留规则 |
|---|---|---|
| `libraries` | Library 登记与状态 | 永久；`removed` 状态不删行 |
| `schema_migrations` | 迁移历史 | 永久 |
| `app_settings` | 全局键值 | 永久 |
| `courses` | 课程分组 | 随 Library 删除级联 |
| `lessons` | 课堂主记录 | 永久；软删除进 `removed_lessons` |
| `removed_lessons` | 可恢复的删除 | 永久（用户显式清除才删） |
| `objects` | 物理对象元数据 | 永久；仅当零引用且用户确认才 GC |
| `object_locations` | 对象在磁盘上的位置 | 随 Library 级联 |
| `assets` | 逻辑资料 | 永久 |
| `asset_versions` | 版本链 | 永久（只增不改） |
| `lesson_assets` | 课堂↔资料 + 审批 | 随课堂级联 |
| `note_revisions` | 每次生成/编辑 | 永久 |
| `notes` | 条目 | 随 revision 级联 |
| `lesson_summaries` | 课堂总览 | 永久（按 revision 保留） |
| `transcript_revisions` | 转录版本 | 永久 |
| `transcript_segments` | 分段 | 随 revision 级联 |
| `speaker_segments` | 说话人分段 | 随 revision 级联 |
| `stage_results` | 无固定 schema 的产物 | 永久 |
| `artifacts` | 内容寻址产物 | 永久 |
| `artifact_refs` | artifact↔课堂 | 随课堂级联 |
| `jobs` | 队列 | 完成 90 天后可清（配置项） |
| `stage_attempts` | 执行记录 | 永久（审计价值） |
| `storage_operations` | 进行中的文件操作 | `committed` 30 天后可清 |
| `model_catalog` | 已知模型 | 永久 |
| `model_installations` | 本机安装 | 卸载时删除 |
| `model_usage_refs` | 租约 | `released_at` 非空 30 天后可清 |
| `backup_sets` | 备份记录 | 按保留策略 |
| `backup_objects` | 备份内容清单 | 随 backup_set 级联 |

## 6. 并发与锁

### 6.1 必须设置的 pragma

**[事实]** 现在只有 `journal_mode = WAL`（`library.rs:120`）和快照用的 `journal_mode = DELETE`（`backup.rs:64`）。

SQL 草案开头补了四条：

```sql
PRAGMA foreign_keys = ON;      -- SQLite 默认 OFF，不设则所有外键形同虚设
PRAGMA journal_mode = WAL;     -- 读写并行
PRAGMA synchronous = NORMAL;   -- WAL 下 FULL 过保守，NORMAL 足够
PRAGMA busy_timeout = 5000;    -- 默认 0 = 立即失败，桌面应用必须有等待
```

**每一条都是真实缺陷的修复**，不是习惯性配置。验证结果见 §9。

### 6.2 单写入者策略

```
┌─────────────┐
│  React UI   │─┐
└─────────────┘ │  读（多连接，WAL 并行）
                ├──────────► classroom.db
┌─────────────┐ │  写（单一连接，串行）
│ Rust Coord. │─┘
└─────────────┘
        ▲
        │ 不直接写库
┌─────────────┐
│ Python Worker│──► 只返回 JSON，由 Rust 落库
└─────────────┘
```

**[决策]** 任务书要求"禁止让 Python Worker 直接修改正式数据库"。这与现有实现一致——worker 通过 JSONL IPC 返回结果，落库在 Rust。

### 6.3 事务边界

按**领域操作**划分，不按 UI 操作：

| 操作 | 事务范围 |
|---|---|
| 导入一节课 | `lessons` + `lesson_assets` + `assets` + `objects` + `asset_versions` + `storage_operations` |
| 保存人工笔记 | `note_revisions` + `notes` |
| 提交一次 stage 结果 | `stage_attempts` + 对应结果表 |
| 删除课堂 | `lessons` → `removed_lessons`（同事务） |

**不同事务**：文件写入与数据库提交无法原子（见 `object-artifact-store-2.1.md` §崩溃恢复）。

### 6.4 长任务下的锁竞争

**[事实]** `cleanup` stage 实测跑了 **1,270,436 ms**（21 分钟），`notes` 605 秒，`asr` 510 秒。

长任务期间：

- **不能**持有事务（SQLite 事务阻塞整个库的写）
- **必须**每完成一段就提交（检查点）

结论：长任务不包在单个事务里，而是分成多个短事务，用 `stage_attempts` 记录进度。

## 7. 全文检索

### 7.1 策略

两张 FTS5 虚拟表，`content=` 指向源表，触发器同步：

```sql
CREATE VIRTUAL TABLE notes_fts USING fts5(
    text, content='notes', content_rowid='id',
    tokenize='unicode61 remove_diacritics 2'
);
```

**为什么用 `content=`（外部内容表）而不是独立表**：避免同一份文本存两遍。代价是查询后要 JOIN 回源表。

**`unicode61` 分词器对中文的限制**：它按空格和标点切分，**中文整句会成为一个 token**。

**这是已知限制，必须写进文档而不是假装支持**：

| 语言 | 效果 |
|---|---|
| 英文 | 正常按词切分 |
| 中文 | 只有整句能精确匹配，无法按词检索 |

**改进方案（未实现，见 Q9）**：引入 `simple` 分词器 + 应用层按字 bigram 切分后写入隐藏列。这会让索引膨胀约 2 倍。

**当前建议**：先用 `unicode61`，中文检索退化为 `LIKE '%关键词%'`。如果实测体验不可接受，再引入 bigram。

## 8. 迁移示例：v4 → 2.1

只给**一个表**的完整示例（课堂主表），其余同构。

### 8.1 Expand（新增列，旧程序仍可读）

```sql
-- v5: 增加新列，不动旧 data 列
ALTER TABLE lessons ADD COLUMN library_id TEXT;
ALTER TABLE lessons ADD COLUMN course_id TEXT;
ALTER TABLE lessons ADD COLUMN title TEXT;
ALTER TABLE lessons ADD COLUMN lesson_date TEXT;
ALTER TABLE lessons ADD COLUMN status TEXT;
ALTER TABLE lessons ADD COLUMN summary_version INTEGER NOT NULL DEFAULT 0;
ALTER TABLE lessons ADD COLUMN summary_dirty INTEGER NOT NULL DEFAULT 0;
```

此时 `lessons(id, data)` 仍可用，新列全为 NULL / 默认值。

### 8.2 Migrate（从 JSON 填充）

```sql
UPDATE lessons SET
    library_id  = (SELECT id FROM libraries WHERE state != 'removed' LIMIT 1),
    title       = json_extract(data, '$.title'),
    lesson_date = json_extract(data, '$.date'),
    status      = json_extract(data, '$.status'),
    summary_version = COALESCE(json_extract(data, '$.summary_version'), 0),
    summary_dirty   = COALESCE(json_extract(data, '$.summary_dirty'), 0);
```

`course_id` 需要 JOIN `courses`，在 Rust 侧做。

### 8.3 Validate（计数与 hash 对照）

```sql
-- 每个课堂的 asset 数量必须与 JSON 里的一致
SELECT l.id, json_array_length(json_extract(l.data, '$.assets')) AS expected,
       (SELECT count(*) FROM lesson_assets la WHERE la.lesson_id = l.id) AS actual
FROM lessons l
WHERE expected != actual;
-- 必须返回 0 行
```

### 8.4 Switch（读取路径切换）

应用改为读新列 + 新表。`legacy_json` 仍保留，作为回退。

### 8.5 Contract（清理）

**只能在 N 个版本无回退报告之后**（见 Q4）。届时：

```sql
-- 不删列，只置空（删列会破坏旧版程序）
UPDATE lessons SET legacy_json = NULL WHERE legacy_json IS NOT NULL;
```

## 9. 验证记录

在隔离库中实测（SQLite 3.49.1，`schema21-test.db`）：

```
建库                     成功
业务表                   28 张
foreign_keys             1（开启）
journal_mode             wal
busy_timeout             5000
一节课完整链路插入        成功（library→course→lesson→object→asset→
                              asset_version→lesson_asset→transcript_revision→
                              segments→speaker→note_revision→note）
FTS notes 命中           1（'幂法则'）
FTS transcript 命中      3（'seg'）
```

**约束拦截验证**（5/5 通过）：

| 场景 | 结果 |
|---|---|
| 外键指向不存在的 library | `FOREIGN KEY constraint failed` |
| `end_ms < start_ms` | `CHECK constraint failed: end_ms >= start_ms` |
| `sha256` 长度不是 64 | `CHECK constraint failed: length(sha256) = 64` |
| 同库同名课程 | `UNIQUE constraint failed: courses.library_id` |
| 删除仍被资产引用的对象 | `FOREIGN KEY constraint failed` |

**未验证**：并发写入（需要多进程）、10 万行量级性能、FTS 中文分词质量。这三项列入 `storage-test-strategy-2.1.md`。

## 10. 未决事项

| # | 问题 | 影响 |
|---|---|---|
| Q1 | 数据库本体位置 | `libraries` 是否需要 `is_default` 标记 |
| Q5 | Object Store 隔离粒度 | `object_locations` 是否允许同一对象跨多 Library 各存一份（现设计允许） |
| Q9 | 中文 FTS 分词 | 是否引入 bigram |
| Q10 | 单库行数上限 | 几十个 Library × 上千节课时是否需要分区策略 |

## 11. 已知取舍

| 取舍 | 代价 | 为什么不选另一个 |
|---|---|---|
| 词级时间戳存 JSON | 无法只查词 | 从无此查询需求 |
| `stage_attempts` 单层 | 无法表达"整轮重跑" | 代码里没有 run 概念 |
| 中文 FTS 退化 | 按词检索不准 | bigram 会让索引翻倍，先测再定 |
| 不建引用计数表 | GC 时需实时计算 | 计数器容易与真实引用不一致 |
| 保留 `legacy_json` | 存储翻倍直到 Contract | 旧程序兼容是硬要求 |
