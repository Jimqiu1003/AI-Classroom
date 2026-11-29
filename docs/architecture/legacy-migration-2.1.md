# Legacy Migration 2.1 — RC1/RC2 数据迁移路线

- **状态**：可用（Contract 时机依赖 Q4）
- **上游**：[`ADR-Storage-2.1.md`](./ADR-Storage-2.1.md) 决策 4
- **基线**：`main@9127e5a`，实测库 `user_version = 4`

---

## 1. 目标

把现有的 `lessons(id, data)` JSON 模型，逐步迁移到 Schema 2.1 的关系模型，同时：

1. **不丢任何数据**——包括那 1190 段 speaker 和 193 段词级 ASR
2. **不一次删旧 JSON**——保留到验收通过
3. **可中断续做**——每一步有检查点
4. **可回滚**——每步迁移前有快照
5. **可验证**——有可执行的对照检查

## 2. 迁移前的真实数据盘点

**[事实]** 当前库 `C:\Users\Jim\Documents\录音`：

### 2.1 数据库

```
user_version   4
integrity      ok（PRAGMA integrity_check）
表             7 张
lessons        4 行
removed_lessons 2 行
cloud_requests  7 行
```

### 2.2 课堂内容

| 标题 | 笔记 | ASR 段 | speaker 段 | asset 数 |
|---|---|---|---|---|
| `children have jobs` | 137 | 193 | 1190 | 8 |
| `Experience` | 58 | — | — | 1 |
| `read and write` | 41 | — | — | 1 |
| `unit3.1` | 24 | — | — | 1 |
| **合计** | **260** | | | **11** |

（"—" 表示该课未跑 ASR/speaker 阶段，不是 0 段）

### 2.3 文件

```
assets/            13 个文件，514.2 MB
  其中重复          175.1 MB（2 组，各 2 份）
库根原始录音        6 个文件，86.2 MB
  其中与 assets 重复 1 个（录音 (3).mp3 ≡ 789652a7….mp3）
models/            14.5 GB（2.1 移出，见模型文档）
```

### 2.4 JSON 内部结构（单节课的完整键）

```
id, course, title, date, status, active_step
assets[]              {id, kind, name, path, sha256, size}
approved_assets[]     asset id 列表
results{}             "<asset_id>/<stage>" → 各种形态
  ├─ notes[]          {kind, source, text}
  ├─ asr[]            {start, end, text, words}
  ├─ cleanup[]        字符串数组，与 asr 一一对应
  ├─ speakers[]       {start, end, speaker}
  ├─ verify{}         {alternatives: {int: str}, status}
  └─ vision[]         {native, page, preview, text}
runs{}                "<asset_id>/<stage>" → {asr, duration_ms, llm, source_sha256, worker_version}
edits{}               （实测为空）
history[]             （实测为空）
summary[]             {kind, schema_version, sources, text, topic}
summary_sources{}     "<asset_id>" → notes[]
summary_version, summary_dirty, summary_created_at
llm_route{}           {model, provider, reuse_console}
```

**这个结构是迁移的唯一依据**。文档与代码冲突时以实测为准。

## 3. 五阶段总纲

任务书给定：**Expand → Migrate → Validate → Switch → Contract**。

| 阶段 | 做什么 | 旧程序能否打开 | 新程序能否打开 |
|---|---|---|---|
| **Expand** | 加新列/新表，不动旧数据 | 能（忽略新列） | 能（旧 JSON 优先） |
| **Migrate** | 从旧数据填充新结构 | 能 | 能 |
| **Validate** | 双向对照，必须全绿 | 能 | 能 |
| **Switch** | 读取路径切到新结构 | 能（仍读旧列） | 能（新路径优先） |
| **Contract** | 清空旧列 | **不能** | 能 |

**关键性质**：前四个阶段旧程序都能打开库。只有 Contract 才破坏兼容。这是"不删旧字段直到验收通过"的实现方式。

## 4. 十二个 Phase

### Phase 1 — 盘点与备份

| 项 | 内容 |
|---|---|
| **前置** | 应用关闭；磁盘剩余空间 > 库大小 × 1.5 |
| **执行** | ① `create_database_snapshot` 到 `backups/pre-migration-<ts>/`<br>② 记录文件清单（路径 + 大小 + SHA-256）到 `storage_operations.detail`<br>③ 统计每节课的 asset/notes/asr/speaker 行数 |
| **检查点** | 快照文件存在且 `integrity_check = ok`；清单写入且行数 > 0 |
| **失败处理** | 任一步失败 → 中止，不进入 Phase 2 |
| **回滚** | 无需回滚（只读） |
| **验收** | 快照可独立打开；清单含 4 节课 / 11 个 asset / 260 条笔记 |

### Phase 2 — 建立新 Schema

| 项 | 内容 |
|---|---|
| **前置** | Phase 1 通过 |
| **执行** | `schema-2.1.sql` 中的表以 `CREATE TABLE IF NOT EXISTS` 执行；`user_version = 5` |
| **检查点** | 28 张表存在；`foreign_keys` 能开启 |
| **失败处理** | 事务回滚，库保持 v4 |
| **回滚** | 直接回滚事务（旧表未动） |
| **验收** | `PRAGMA user_version = 5`；旧表 `lessons(id, data)` 仍可读 |

**注意**：这一步**不**重命名或修改 `lessons` 表，只新增表和列。旧程序看到 `user_version = 5` 会拒绝打开（`schema.rs:78` 的行为）——这是**预期的**，因为新版本一边升级一边写。

> 若要允许旧程序继续打开，需要把版本号策略改成"读时容忍更高版本"。**不建议**：那会让旧程序误读新结构。宁可明确拒绝。

### Phase 3 — 迁移 Library Registry

| 项 | 内容 |
|---|---|
| **前置** | Phase 2 通过 |
| **执行** | 插入一行 `libraries`：`id = uuid`（新生成），`root_path = <库根绝对路径>`，`state = 'online'`。<br>若库根含 `models/`，记录到 `app_settings` 以便 Phase 11 处理 |
| **检查点** | `libraries` 恰好 1 行，`root_path` 与实际路径一致 |
| **失败处理** | 回滚 |
| **回滚** | `DELETE FROM libraries` |
| **验收** | `SELECT root_path FROM libraries` 等于库根 |

**注意**：`library_id` 是新生成的 UUID，**不是**旧 lesson id。它是后续所有记录的归属键。

### Phase 4 — 迁移课程与课堂

| 项 | 内容 |
|---|---|
| **前置** | Phase 3 通过 |
| **执行** | ① 从 `lessons.data` 的 `$.course` 去重生成 `courses`<br>② 逐课填 `lessons` 的新列：`library_id`、`course_id`、`title`、`lesson_date`、`status`、`summary_version`、`summary_dirty`<br>③ `legacy_json` 保留原 `data` 全文 |
| **检查点** | `SELECT count(*) FROM lessons` 与旧表行数一致（4）；`course_id` 非空率 100% |
| **失败处理** | 事务回滚 |
| **回滚** | `UPDATE lessons SET <新列> = NULL` |
| **验收** | 每节课的 `title`/`lesson_date`/`status` 与 JSON 里的 `$.title`/`$.date`/`$.status` 逐字相等 |

### Phase 5 — 迁移 Asset Registry

| 项 | 内容 |
|---|---|
| **前置** | Phase 4 通过 |
| **执行** | 对每节课 `$.assets[]` 中每一项：<br>① `objects` 行（`sha256`、`byte_size = $.size`、`media_kind = $.kind`）<br>② `object_locations` 行（`relative_path` 由 `$.path` 相对库根推导）<br>③ `assets` 行（`id = $.id`，沿用旧 asset_id）<br>④ `asset_versions` 行（`reason = 'import'`）<br>⑤ `lesson_assets` 行（`approved` 由 `$.approved_assets` 是否包含该 id 决定） |
| **检查点** | `assets` 行数 = 旧 JSON 中不重复 asset id 数（11）；`lesson_assets` 行数 = 各课 asset 数之和 |
| **失败处理** | 事务回滚 |
| **回滚** | 按 `library_id` 删除 |
| **验收** | 每个 asset 的 `current_sha` 等于旧 JSON 的 `$.sha256`；`approved` 标记与 `approved_assets` 一致 |

**这是最容易出错的一步**：同一个 asset 可能出现在多节课（当前数据里没有，但结构允许）。实现时必须按 `sha256` 去重 `objects`，按 `id` 去重 `assets`。

### Phase 6 — 迁移 Object Store（文件重排）

| 项 | 内容 |
|---|---|
| **前置** | Phase 5 通过；**Phase 1 的文件清单已记录** |
| **执行** | ① 对每个既有对象：`assets/<kind>/<lesson>/<asset>.ext` → `objects/sha256/<xx>/<hash>`<br>② 同 hash 已存在则只更新 `object_locations`，**删除多余副本**<br>③ 每移动一个文件，更新 `storage_operations` |
| **检查点** | 磁盘文件数 = `objects` 表行数（去重后应为 11，不是 13）；每个文件 hash 可复算 |
| **失败处理** | 中止并保留已完成部分；**不删除任何原文件**直到全部校验通过 |
| **回滚** | 反向移动 + 删除 `objects` 目录 |
| **验收** | 去重后总大小 ≈ 339 MB（514 − 175）；11 个文件全部 hash 匹配 |

**重要**：这一步实测能回收 **175 MB**。但**必须先复制到新位置、校验通过、再删旧文件**，不能直接移动——移动中途失败会两边都没有。

### Phase 7 — 迁移 Notes 与 Transcript

| 项 | 内容 |
|---|---|
| **前置** | Phase 6 通过 |
| **执行** | 对每节课的 `$.results`：<br>① `<asset>/notes` → `note_revisions`（`origin = 'ai'`，一条）+ `notes`（N 条，保留 `ordinal`）<br>② `<asset>/asr` → `transcript_revisions`（一条）+ `transcript_segments`（N 条，`text`、`words_json`）<br>③ `<asset>/cleanup` → 回填到对应 segment 的 `clean_text`（按 ordinal 对齐）<br>④ `<asset>/speakers` → `speaker_segments`<br>⑤ `<asset>/verify`、`<asset>/vision` → `stage_results`（`result_json`）<br>⑥ `$.summary` → `lesson_summaries`<br>⑦ `$.runs` → `stage_attempts` |
| **检查点** | 每张表的行数与 Phase 1 的统计逐课相等（允许 0，不允许少） |
| **失败处理** | 按 lesson 逐课提交，失败只影响该课 |
| **回滚** | 按 `lesson_id` 删除 |
| **验收** | `children have jobs` 的 `speaker_segments` = 1190 行；`transcript_segments` = 193 行；`cleanup` 与 `asr` 的 ordinal 一一对应 |

**`cleanup` 的对齐是这一步最容易错的地方**：它是纯字符串数组，与 `asr` 靠**索引**对应，不靠 id。如果两数组长度不等（数据损坏），必须报警而不是静默截断。

### Phase 8 — 迁移 Artifact 与 Workflow

| 项 | 内容 |
|---|---|
| **前置** | Phase 7 通过 |
| **执行** | ① 扫描 `artifacts/` 目录，为每个文件建 `artifacts` 行（`id = hash`）<br>② `$.summary_artifact` 等引用 → `artifact_refs`<br>③ 旧 `jobs` 表 → 新 `jobs`（`lesson_id`、`state = 'done'`）<br>④ 旧 `cloud_requests` → `stage_attempts`（保留 `attempt_id`、`state`、`provider`、`error_class`） |
| **检查点** | `stage_attempts` 行数 ≥ `cloud_requests` 行数（7） |
| **失败处理** | 事务回滚 |
| **回滚** | 删除新增行 |
| **验收** | 每条 `cloud_requests` 都能在新表按 `id` 找到对应行，字段逐一相等 |

### Phase 9 — 迁移 Backup 元数据

| 项 | 内容 |
|---|---|
| **前置** | Phase 8 通过 |
| **执行** | 扫描 `backups/` 目录，为每个既有备份建 `backup_sets` 行（`state = 'verified'` 若目录完整，否则 `corrupt`） |
| **检查点** | 行数 = 备份目录数 |
| **失败处理** | 跳过单个失败项，记录警告 |
| **回滚** | `DELETE FROM backup_sets` |
| **验收** | 每个历史备份都能在 UI 列出 |

### Phase 10 — 一致性验证

| 项 | 内容 |
|---|---|
| **前置** | Phase 3–9 全部通过 |
| **执行** | 运行 §5 的完整验证清单；结果写入 `storage_operations`（`kind = 'migrate'`, `detail = 验证报告`） |
| **检查点** | 清单全部为绿 |
| **失败处理** | **不进入 Switch**，输出差异报告 |
| **回滚** | 无需回滚（只读校验） |
| **验收** | 见 §5 |

### Phase 11 — 逐步切换读取路径

| 项 | 内容 |
|---|---|
| **前置** | Phase 10 全绿 |
| **执行** | 按功能逐步切：<br>① 课堂列表（读 `lessons` 列，不读 JSON）<br>② 笔记显示（读 `notes`）<br>③ 转录显示（读 `transcript_segments`）<br>④ 说话人（读 `speaker_segments`）<br>⑤ summary（读 `lesson_summaries`）<br>⑥ 写入路径 |
| **检查点** | 每一步切换后跑一次冒烟测试，UI 显示与切换前一致 |
| **失败处理** | 单步回退（改回读 JSON） |
| **回滚** | 特性开关逐项关闭 |
| **验收** | 全部切换后，`legacy_json` 一次都没有被读取（加计数断言） |

**这是迁移真正的风险点**。建议用**特性开关**（`app_settings` 中的 `migration.read_from = 'json' | 'relational'`），可以随时切回。

### Phase 12 — 旧 JSON 进入兼容模式

| 项 | 内容 |
|---|---|
| **前置** | Phase 11 全部切换且稳定运行一段时间（Q4 待定） |
| **执行** | `legacy_json` 保留但不再读取；标记 `app_settings.migration.legacy = 'archived'` |
| **检查点** | 无代码路径读取 `legacy_json` |
| **失败处理** | 只需改开关 |
| **回滚** | 改回 `'active'` |
| **验收** | 全量搜代码，`legacy_json` 只出现在迁移模块 |

**Contract（清空 `legacy_json`）不在本阶段**。它需要额外的版本数（Q4）和一次独立 PR。

## 5. 一致性验证清单

Phase 10 必须全部通过：

| # | 检查 | SQL / 方法 | 期望 |
|---|---|---|---|
| 1 | 课堂数量 | `count(lessons)` vs 旧表 | 相等（4） |
| 2 | 课程数量 | `count(courses)` vs JSON 去重 | 相等（2） |
| 3 | Asset 数量 | `count(assets)` vs JSON 去重 id | 相等（11） |
| 4 | Object 数量 | `count(objects)` vs 磁盘文件 | 相等（去重后 11） |
| 5 | 原始文件 hash | 逐文件复算 vs `objects.sha256` | 全部相等 |
| 6 | 笔记总数 | `count(notes)` vs JSON `notes` 总数 | 相等（260） |
| 7 | ASR 段数 | `count(transcript_segments)` vs JSON `asr` | 相等 |
| 8 | speaker 段数 | `count(speaker_segments)` vs JSON `speakers` | 相等（1190 for 最大课） |
| 9 | cleanup 对齐 | `clean_text` 非空率 = JSON cleanup 非空率 | 相等 |
| 10 | Artifact 引用 | `count(artifact_refs)` vs JSON 中的引用 | 相等 |
| 11 | Workflow 记录 | `count(stage_attempts)` ≥ `count(cloud_requests)` | ≥ |
| 12 | 人工修订 | `count(note_revisions where origin='human')` | = JSON `edits` 非空数（实测 0） |
| 13 | 外键完整性 | `PRAGMA foreign_key_check` | 空结果 |
| 14 | 数据库完整性 | `PRAGMA integrity_check` | `ok` |
| 15 | 孤儿对象 | `objects` 无对应文件 | 0 |
| 16 | 孤儿文件 | 文件无对应 `objects` 行 | 0 |

**13、14 是硬门禁**。任何一条失败都不能进入 Switch。

## 6. 中断与续做

用户中途关应用、断电、进程被杀都可能发生。

### 6.1 检查点机制

每个 Phase 完成后写一行：

```sql
INSERT INTO storage_operations(id, kind, target, state, detail)
VALUES (?, 'migrate', 'phase-7', 'committed', '{"lesson":"...","rows":193}');
```

重启时：

```
SELECT target FROM storage_operations WHERE kind='migrate' AND state='committed';
→ 跳过已完成的 Phase
→ 从下一个未完成的继续
```

### 6.2 单课级别的续做

Phase 7 按 lesson 逐课提交。重启后：

```sql
SELECT id FROM lessons
WHERE id NOT IN (
  SELECT DISTINCT lesson_id FROM transcript_revisions
);
→ 这些课的 Phase 7 未完成
```

**不要**用"事务是否提交"判断——事务提交了但 op 记录没写的情况是存在的。以**数据是否存在**为准。

### 6.3 `.partial` 残留

Phase 6 的文件移动可能留下临时文件。启动时扫描 `staging/` 与 `*.partial`，按 `storage_operations` 的 `pending` 记录决定续做还是清理。

## 7. 回滚策略

| 阶段 | 回滚方式 | 数据损失 |
|---|---|---|
| Phase 1 | 无（只读） | 无 |
| Phase 2 | 回滚事务 | 无 |
| Phase 3–9 | 按 `library_id` 删除新行 | 无（旧数据未动） |
| Phase 6 | 反向移动文件 | 无（原文件保留到校验通过） |
| Phase 10 | 无（只读） | 无 |
| Phase 11 | 关特性开关 | 无 |
| Phase 12 | 改开关回 `active` | 无 |
| **Contract** | **无法回滚** | 旧 JSON 永久消失 |

**Contract 是唯一不可回滚的一步**，因此它必须：
1. 单独一个 PR
2. 需要用户显式确认
3. 执行前再备份一次

## 8. 迁移 UI

用户在迁移期间的体验必须明确：

```
正在升级课堂库（3/12）
  已完成：备份、建表、课程、课堂、资料
  进行中：笔记与转录   [████████░░] 68%
     children have jobs  已完成
     Experience          进行中…
  剩余：Artifact、备份元数据、验证

  [暂停]  [查看详情]

⚠ 升级期间请不要关闭应用
```

**不做**：
- 不显示技术细节（表名、SQL）
- 不显示预计剩余时间（估算会不准，失信）
- 不在失败时弹通用错误框——要说明**哪一步失败、原数据是否完好、下一步怎么做**

## 9. 迁移后必须能证明的事

任务书要求"迁移后需要能够证明"：

| 要证明的 | 用什么证明 |
|---|---|
| 课堂数量一致 | §5 第 1 项 |
| Asset 数量一致 | §5 第 3 项 |
| 原始文件 Hash 一致 | §5 第 5 项（逐文件复算） |
| 人工笔记修改一致 | §5 第 12 项 |
| 历史版本完整 | `note_revisions` / `transcript_revisions` 行数 ≥ 1/课 |
| Artifact 引用完整 | §5 第 10 项 |
| Workflow 状态完整 | §5 第 11 项 + `stage_attempts.state` 分布对照 |

**这份清单要作为迁移报告的固定输出**，用户可以在 UI 里查看和导出。

## 10. 未决

| # | 问题 | 影响 |
|---|---|---|
| Q4 | 兼容读取退出条件（Phase 12 与 Contract 之间隔几个版本） | Contract 的时间点 |
| Q15 | 迁移是否允许用户暂停后永久停留在中间状态 | UI 与检查点设计 |
| Q16 | `user_version` 跳到 5 后旧程序拒绝打开，用户是否接受 | 是否要改成"容忍更高版本只读" |
