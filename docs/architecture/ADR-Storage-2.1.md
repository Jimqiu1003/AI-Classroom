# ADR: Storage Architecture 2.1

- **状态**：**已冻结**（2026-11-29 负责人确认 Q1=A / Q5=A / Q16=A / Q23=A）
- **日期**：2026-11-29
- **审计基线**：`main@9127e5a`
- **部分取代**：`docs/decisions/ADR-0003-immutable-sources-and-evidence.md`、`ADR-0005-sqlite-and-filesystem.md`
- **相关文档**：`storage-architecture-2.1.md`、`database-schema-2.1.md`、`storage-open-decisions-2.1.md`

本文区分四类内容，全文均显式标注：

| 标记 | 含义 |
|---|---|
| **[决策]** | 项目负责人已确认，不得擅自更改 |
| **[事实]** | 从当前代码与真实数据库读取所得，附路径与行号 |
| **[建议]** | 架构师设计建议，**尚未获得批准** |
| **[未决]** | 需要负责人拍板，见 `storage-open-decisions-2.1.md` |

---

## 1. 审计结论：现状与 2.1 目标之间的真实差距

### 1.1 当前存储形态

**[事实]** 数据库只有 7 张表，业务数据几乎全部存在 `lessons.data` 这一列 JSON 里。

`crates/storage/src/schema.rs:6-20`：

```sql
CREATE TABLE IF NOT EXISTS lessons(id TEXT PRIMARY KEY, data TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS courses(name TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS jobs(lesson TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS cloud_requests(...);
```

**[事实]** 真实数据库（`C:\Users\Jim\Documents\录音\database\classroom.db`，`user_version = 4`）的表清单与行数：

| 表 | 列数 | 行数 | 职责 |
|---|---|---|---|
| `lessons` | 2 | 4 | `id` + `data`（整课 JSON） |
| `courses` | 1 | 2 | 课程名去重 |
| `jobs` | 1 | 1 | 仅标记"有任务"，无状态 |
| `job_queue_order` | 3 | 0 | 队列顺序 |
| `removed_lessons` | 2+1 | 2 | 软删除的整课 JSON |
| `source_imports` | 4 | 0 | 导入批次（崩溃恢复用） |
| `cloud_requests` | 15 | 7 | 云端调用记账 |

**[事实]** 单节课 JSON 的实际规模（`children have jobs`，4 节课中最大的一节）：

| 字段 | 规模 |
|---|---|
| `results["<asset>/speakers"]` | **1190 段** `{start, end, speaker}` |
| `results["<asset>/asr"]` | **193 段** `{start, end, text, words}`（含词级时间戳） |
| `results["<asset>/cleanup"]` | 193 条字符串 |
| `results["<asset>/notes"]` | 84 条 `{kind, source, text}` |
| `summary` | 27 条 `{kind, schema_version, sources, text, topic}` |
| `runs` | 20 个键，每个含 `asr/duration_ms/llm/source_sha256/worker_version` |
| `assets` | 8 条 `{id, kind, name, path, sha256, size}` |

这意味着：**任何一次编辑都要读写整个 JSON**，包括那 1190 段 speaker 和 193 段词级 ASR。

### 1.2 与 2.1 目标的差距

| 能力 | 现状 | 代码位置 | 2.1 目标 |
|---|---|---|---|
| 关系模型 | 单列 JSON | `schema.rs:8` | 分表 + 外键 |
| 内容寻址 | 仅 Artifact 有 | `artifact.rs:12` | Asset 与 Artifact 统一 |
| 资产去重 | 无（UUID 命名） | lesson JSON `path` | SHA-256 寻址 |
| 模型位置 | 库内 `models/` | `models.rs:219` | 全局共享 |
| 模型多版本 | **已有** | `models.rs:214` | 保留并扩展 |
| 模型校验 | **已有** | `models.rs:318` | 保留并扩展 |
| 库级备份 | **已有** | `library_backup.rs:26` | 扩展为完整课堂备份 |
| 迁移框架 | **已有**（增量+快照） | `schema.rs:68-117` | 沿用同一模式 |
| 缓存租约 | **已有** | `cache.rs:90` | 扩展到 Object GC |
| `foreign_keys` | **未开启** | 无 | 必须开启 |
| `busy_timeout` | **未设置** | 无 | 必须设置 |

### 1.3 需要保留的优点

**[事实]** 以下几处实现质量良好，2.1 应当沿用而不是重写：

1. **迁移前自动快照**（`schema.rs:81-87`）：版本 0–3 升级前先 `create_database_snapshot`。
2. **迁移期间双重校验**（`schema.rs:92-104`）：进事务前读一次版本，进事务后再读一次，不一致就放弃。
3. **原子发布**（`source.rs:95-116`）：先写 `.partial` → `sync_all` → 算 hash → `hard_link` 到正式名 → 删 partial。杀进程只会留下 `.partial`，正式文件要么存在要么不存在。
4. **快照脱离 WAL**（`backup.rs:62-70`）：快照后立刻 `journal_mode = DELETE` + `integrity_check`，保证快照可独立打开。
5. **缓存租约清理**（`cache.rs:90`）：`prune_stage_cache(active_keys)` 只在给定活跃集合之外删除。
6. **未来版本拒绝**（`schema.rs:78`）：`newer => Err("此课堂库的版本为 N，请用支持它的应用打开")`。

---

## 2. 决策记录

### 决策 1：全局单一 SQLite **[决策]**

**内容**：整个应用使用**一份**权威 SQLite 数据库，管理所有 Library；课堂通过稳定的 `library_id` 隔离；Python Worker 不直接写库，写入统一由 Rust Storage Coordinator 负责。

**理由**（由需求方给出）：单一权威源避免多库之间的一致性黑洞，迁移、备份、搜索、跨库统计都只需处理一个事务边界。

**架构师的补充分析 [建议]**：

需求方同时要求"不得未经分析就将所有用户数据放到一个无法独立迁移的全局目录"。这两条并不冲突，但必须把**数据库**与**对象文件**分开考虑：

| 层 | 位置 | 是否可独立迁移 |
|---|---|---|
| 权威数据库 | 全局 App Data | 否（全局唯一） |
| Library 对象文件 | 各自 Library 根 | 是（整目录搬走即可） |
| 模型 | 全局 Model Store | 不随 Library 走 |

**结论 [已定]**：采用**单库 + 多 Library 对象根**的混合形态。负责人 2026-11-29 确认。

- 数据库中 `libraries` 表登记每个 Library 的 `root_path`、`volume_id`、状态。
- 对象文件按 Library 分别存放，**不**集中到一个全局目录。
- Library 可以在不同磁盘上；数据库知道它们在哪。
- 单个 Library 目录可整体备份/迁移/外置盘拔走；数据库记录其状态为 `offline`。

这与"全局单一 SQLite"完全兼容——全局的只是**登记与元数据**，不是物理文件。

**[已定]** Q1 = A：数据库固定在 `%LOCALAPPDATA%\AI Classroom\classroom.db`，不跟随任何 Library。

### 决策 2：完整课堂备份，不含模型权重 **[决策]**

**内容**：备份包含全部课堂数据、全部历史、全部正式素材；不含模型权重、可再生缓存、临时文件、Runtime 安装包。备份须记录模型 ID/版本/Revision/SHA-256/来源，恢复后可提示重装。凭据不得明文入备份。

**[事实]** 现有 `backup_library`（`library_backup.rs:26`）已备份 SQLite + `assets` + `derived`，但：

- 不记录模型清单
- 不区分"外部引用"文件（`storage: "external"` 的 asset 只记路径，文件不在库内）
- 无 Manifest 校验清单

**[建议]** 备份格式升级为**带 Manifest 的自描述包**：

```
backup-<timestamp>/
  manifest.json          # 版本、范围、对象清单、hash、模型需求、外部引用告警
  database/classroom.db  # create_database_snapshot 产出的独立快照
  objects/sha256/...     # 按内容寻址排列
  ...（不再按 lesson 分目录）
```

Manifest 必须能让恢复方在**不读数据库**的前提下判断：这个备份完不完整、缺什么。

**[已定]** Q23 = A：备份采用「全局快照 + 按 `library_id` 导出子集」。
（Q2 外部引用是否纳入备份仍待定。）

### 决策 3：全局共享 Model Store **[决策]**

**内容**：模型不再跟随 Library，全局一份，支持多版本共存、断点续传、SHA-256 校验、Manifest、激活、回退、租约、安全卸载、自定义根目录；模型权重与 Runtime 分离。

**[事实]** 现有实现已具备大部分能力，只是**位置在库内**：

`apps/desktop/src-tauri/src/models.rs`：

| 能力 | 行号 | 实现 |
|---|---|---|
| 模型根 | `219` | `root.join("models")` ← **库内** |
| 多版本共存 | `214` | `models/.versions/<id>/<version>` |
| 下载队列 | `220` | `models/.downloads` |
| 激活指针 | `513` | `models/.active` |
| Manifest | `18` | `.classroom-model.json` |
| 校验 | `318` | `verify_installed` |
| 断点续传 | `277` | `transfer(..., pause: &AtomicBool)` |

**[建议]** 2.1 只做三件事，不重写：

1. 把 `root` 从 Library 根换成全局 App Data（`Model Root` 可配置）。
2. 增加**生命周期状态机**：`declared → downloading → installed → verified → ready`，明确"装好 ≠ 可用"。
3. 增加**租约表**（`model_usage_refs`），正在跑的课堂任务持有租约，卸载时必须等租约释放。

**[未决]** Q3：模型已经在一个库的 `models/` 下（当前用户有 14.5 GB），迁移时是移动（省空间，但迁移期间该库不可用）还是复制后校验再删（安全，但要临时双倍空间）？

### 决策 4：渐进式旧数据兼容 **[决策]**

**内容**：保留旧 JSON 读取能力，不一次性破坏性重写，不删旧字段直到兼容验收通过，保留稳定 ID，支持中断续做、迁移前备份、迁移后验证、旧数据恢复。采用 Expand → Migrate → Validate → Switch → Contract。

**[事实]** 现有代码已有可复用的迁移骨架（`schema.rs:68-117`），模式为：

```
读 user_version → 若已是目标版本则返回
→ 备份快照
→ BEGIN IMMEDIATE
→ 再读一次版本（防并发）
→ 逐版本 execute_batch
→ 写新 user_version
→ COMMIT
```

**[建议]** 2.1 沿用这个模式，但**每次迁移独立一个版本号**，不合并成一个大跳变。理由：单步失败时只需回滚一步，验证也更细。

**[未决]** Q4：兼容读取的**退出条件**是什么？在旧 JSON 字段上保留多久？建议写入 ADR 时明确"满足 N 个版本 + 无回退报告"，但具体数值需负责人定。

---

## 3. 优先级与不可让步项 **[决策]**

需求方给定优先级：

```
数据安全 > 数据正确性 > 可恢复性 > 可维护性 > 性能 > 存储空间优化
```

由此推导出四条**不可让步**的设计约束：

1. **原始录音永不被覆盖**。任何转码/压缩产物另存，原文件保留直到用户显式确认删除。
2. **人工修订永不被 AI 覆盖**。AI 重生成必须新建 revision，合并需人工确认。
3. **对象引用永不被误回收**。GC 默认关闭，先 Dry Run。
4. **迁移永不在无备份时执行**。

`storage-open-decisions-2.1.md` 中任何与此冲突的选项都必须被否决。

---

## 4. 后果

### 正面

- 单库让跨 Library 统计、全局搜索、一致性校验成为可能。
- 内容寻址消除重复（当前实测重复 175 MB / 514 MB，占 34%）。
- 模型全局化后，新建 Library 不再需要重新下载 14.5 GB。
- 关系模型让 1190 段 speaker 可以按需查询，而不是每次读整课 JSON。

### 负面

- 单库是**单点故障**。库文件损坏影响所有 Library。缓解：WAL + 定期快照 + 完整性检查 + 迁移前备份。
- 单库是**写锁瓶颈**。缓解：单写入者 + `busy_timeout` + 读写分离（见 Schema 文档 §并发）。
- 关系模型让"改一节课"从一次 `UPDATE` 变成跨表事务。缓解：事务边界在领域操作级，不在 UI 操作级。
- 迁移工作量大且不可逆（一旦切换读取路径）。

### 中性

- 现有 `artifact`、`cache`、`backup`、`models` 中的好实现被保留，不是重写。

---

## 5. 已识别的技术风险

| 风险 | 影响 | 缓解 |
|---|---|---|
| `foreign_keys` 未开启 | 新 Schema 的外键形同虚设 | 连接建立后立即 `PRAGMA foreign_keys = ON`，并加测试断言 |
| `busy_timeout` 未设置 | 并发立即失败而非等待 | 设置 5000ms，并测试锁竞争 |
| 单库写入竞争 | 长任务阻塞 UI 读 | 单写者队列 + WAL 读写并行 |
| 1190 段 speaker 的关系化 | 迁移耗时长、验证复杂 | 分批 + 检查点 + 计数校验 |
| 硬链接仅同分区 | 跨盘 Library 无法零成本 | 自动回退复制，行为不变 |
| 旧程序打开新库 | 数据损坏 | `user_version` 未来版本必须拒绝（现有行为，保留） |

---

## 6. 待负责人决定

详见 `storage-open-decisions-2.1.md`，共 8 项。其中 3 项会改变整体形态：

- **Q1** 数据库本体位置（全局固定 / 跟随 Library）
- **Q2** 外部引用素材是否纳入备份
- **Q5** Object Store 按 Library 隔离还是全局共享

**Q1 / Q5 / Q16 / Q23 已于 2026-11-29 定案**，`database-schema-2.1.md` 与 `storage-directory-contract-2.1.md` 随之定稿。剩余未决项见 `storage-open-decisions-2.1.md` 的 P1 / P2。

---

## 7. 冻结记录

本 ADR 在负责人确认后冻结。冻结前，任何实现 PR 不得以此为依据开始编码。

| 日期 | 事件 |
|---|---|
| 2026-11-29 | 初稿，基于 `main@9127e5a` 审计 |
| 2026-11-29 | 负责人确认 Q1=A、Q5=A、Q16=A、Q23=A，**ADR 冻结** |
