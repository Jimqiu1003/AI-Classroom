# Storage Architecture 2.1

- **状态**：已定稿
- **上游**：[`ADR-Storage-2.1.md`](./ADR-Storage-2.1.md)
- **配套**：[database-schema-2.1.md](./database-schema-2.1.md)、[object-artifact-store-2.1.md](./object-artifact-store-2.1.md)、[global-model-store-2.1.md](./global-model-store-2.1.md)
- **基线**：`main@9127e5a`

---

## 1. 一句话概括

**一份全局数据库登记一切；对象文件留在各自的 Library 里可以整目录搬走；模型全局共享不随库走。**

这三句话对应三个不同的归属判断，它们是本架构的全部骨架。

## 2. 五大子系统

```
┌──────────────────────────────────────────────────────────────┐
│                     AI Classroom 2.1                          │
└──────────────────────────────────────────────────────────────┘
        │
        ├── ① Global Database
        │     %LOCALAPPDATA%\AI Classroom\classroom.db
        │     唯一权威业务数据源
        │     登记所有 Library、课堂、资产、笔记、转录、任务
        │
        ├── ② Object & Artifact Store            ← 按 Library 分布
        │     <library>/objects/sha256/xx/<hash>
        │     <library>/artifacts/<hash>.json
        │     <library>/derived/…   （可再生）
        │
        ├── ③ Global Model Store                 ← 全局共享
        │     %LOCALAPPDATA%\AI Classroom\models\{.versions,.downloads,.active}
        │     %LOCALAPPDATA%\AI Classroom\models\runtimes\{python,ffmpeg}
        │
        ├── ④ Cache & Temporary Store            ← 可删
        │     <library>/cache/stages/
        │     <library>/staging/                 （写入中，启动清理）
        │
        └── ⑤ Backup & Archive Vault             ← 可外置
              <用户选择的位置>/backup-<ts>/
```

### 2.1 为什么对象文件不全局化

任务书要求"优先考虑数据安全、Library 可迁移性和生命周期隔离"，并警示"不要未经分析就将所有用户数据放到一个无法独立迁移的全局目录"。

对象文件如果全局化：

| 场景 | 全局 objects | 每库 objects |
|---|---|---|
| 把一节课堂拷给别人 | 需要导出工具 | 整目录即可 |
| 外置盘拔走 | 库里仍有记录，文件不可达 | 整个 Library 标记 offline |
| 删掉一个 Library | 需精细 GC | 删目录即完 |
| 备份一个 Library | 需要遍历全局表 | 目录打包即可 |
| 两个 Library 共享同一录音 | 天然共享 | 各存一份（或硬链接跨盘不行） |

第四、五条是权衡点：全局化能天然共享，但**牺牲了整目录可迁移性**。

**[建议]** 选每库独立。理由：任务书把"数据安全"排第一，"存储空间优化"排最后。为了省一份重复录音而让 Library 无法独立迁移，是把优先级搞反了。

跨 Library 的重复由内容寻址在同一库内解决；跨库重复**接受不优化**。

## 3. 数据归属矩阵

任务书要求"必须清楚说明"的八项，逐项列出：

| 数据 | 归属 | 跨库共享 | 可变 | 可再生 | 进备份 | 可清理 |
|---|---|---|---|---|---|---|
| `classroom.db` | **全局** | — | 是 | 否 | **是** | 否 |
| `objects/`（原始素材） | Library | 否 | **不可变** | 否 | **是** | 零引用 + 确认 |
| `assets` 元数据 | 全局库 | — | id 不变，可换版本 | 否 | **是** | 随课堂 |
| 笔记（含历史） | 全局库 | 否 | **只增不改** | AI 可重生成（新版本） | **是** | 否 |
| 转录（含历史） | 全局库 | 否 | **只增不改** | 可重跑但结果不同 | **是** | 否 |
| 说话人分段 | 全局库 | 否 | 只增不改 | 可重跑 | **是** | 否 |
| `artifacts/` | Library | 否 | **不可变** | 可重生成 | **是** | 随课堂 |
| `derived/`（波形、页面图） | Library | 否 | 是 | **是** | 否 | 随时 |
| `cache/stages/` | Library | 否 | 是 | **是** | 否 | 随时 |
| `staging/` | Library | 否 | — | — | 否 | 启动时 |
| `models/` | **全局** | **是** | 是 | 可重下 | **否** | 未激活 + 无租约 |
| `runtimes/` | **全局** | **是** | 是 | 可重装 | **否** | 未使用 |
| `logs/` | Library | 否 | 是 | 否 | 可选 | 按大小 |
| `backups/` | 可外置 | 否 | 否 | 否 | — | 按保留策略 |

**读法**：
- "可变"列为"不可变"的，是内容寻址的直接结果。
- "可再生"列为"是"的，不进备份——这是决策 2 的落地。
- "可清理"列凡出现条件的，都必须 Dry Run + 用户确认。

## 4. 数据流

### 4.1 导入一节课

```
用户选文件
    ↓
Rust: 判断同卷？
    ├─ 是 → hard_link 进 objects/（零拷贝）
    └─ 否 → 复制进 objects/
    ↓
算 SHA-256 → objects 表 upsert
    ↓
assets + asset_versions + lesson_assets 落库
    ↓
lessons.status = '待处理'
```

### 4.2 AI 处理

```
Worker (Python) 读 objects/ 里的文件
    ↓
返回 JSON（不写库）
    ↓
Rust 落库：transcript_segments / notes / stage_attempts
    ↓
产物写入 artifacts/
```

**[决策]** Worker 不直接写库。这是任务书的硬要求，也符合现有实现（JSONL IPC）。

### 4.3 备份

```
暂停写操作（或进入只读快照模式）
    ↓
create_database_snapshot → 独立 db 文件
    ↓
遍历 objects/ 清单 → 复制到备份目录
    ↓
写 manifest.json（对象清单 + 模型需求 + 外部引用告警）
    ↓
integrity_check + 逐对象 hash 校验
    ↓
backup_sets.state = verified
```

数据库与文件系统**无法原子**——这一点的处理见 `backup-recovery-2.1.md`。

## 5. 技术栈与职责边界

| 层 | 技术 | 职责 | 明确不做 |
|---|---|---|---|
| 界面 | React 19 + TS + Vite | 渲染、交互 | 不直接访问数据库或文件系统 |
| 桥接 | Tauri 2 IPC | 命令转发 | 不含业务逻辑 |
| 存储协调 | Rust（`crates/storage`） | **唯一写数据库者**、文件发布、事务边界 | 不做 AI 推理 |
| AI 推理 | Python 3.12 worker | 转写、笔记、说话人、视觉 | **不写数据库**、不改文件 |
| 数据库 | SQLite（WAL） | 权威业务数据 | 不存大二进制 |
| 文件系统 | NTFS | 对象、模型、缓存 | 不承担一致性保证 |

**"唯一写库者"是并发策略的核心**，不是分层洁癖。SQLite 的写锁是库级的，多写者会互相等待；单写者可以把等待变成排队。

## 6. Library 生命周期

```
        创建                使用                 关闭
         │                   │                    │
         ▼                   ▼                    ▼
   ┌──────────┐       ┌──────────┐        ┌──────────┐
   │ online   │◄─────►│ online   │───────►│ offline  │  外置盘拔走
   └──────────┘       └──────────┘        └──────────┘
        │                   │                    │
        │ 路径失效           │ 用户移除登记         │ 路径变化
        ▼                   ▼                    ▼
   ┌──────────┐       ┌──────────┐        ┌──────────┐
   │  moved   │       │ removed  │        │  online  │  重新定位
   └──────────┘       └──────────┘        └──────────┘
```

| 状态 | 数据库仍可读 | 对象可读 | 允许的操作 |
|---|---|---|---|
| `online` | 是 | 是 | 全部 |
| `offline` | 是 | 否 | 浏览元数据、备份元数据，不能处理 |
| `moved` | 是 | 否 | 提示重新定位 |
| `removed` | 是 | 可选 | 仅恢复登记 |

**关键**：`offline` 状态**不是错误**。外置硬盘拔掉是正常使用场景，UI 应该显示"这个库暂时不可用"而不是报错。

## 7. 与现有代码的对应关系

**[事实]** 现有模块与 2.1 的去留：

| 现有文件 | 行数 | 2.1 处理 |
|---|---|---|
| `schema.rs` | 118 | **沿用迁移框架**，扩展为多步版本 |
| `source.rs` | 313 | 改造：`Copy`/`Reference` → 增加 `Link`，写入目标改内容寻址 |
| `artifact.rs` | 123 | **沿用**，增加 `artifacts` 表登记 |
| `cache.rs` | 138 | **沿用**，租约机制扩展到 object GC |
| `backup.rs` | 85 | **沿用** `create_database_snapshot` |
| `library_backup.rs` | 285 | 扩展：加 Manifest、对象清单、模型需求 |
| `workflow.rs` | 256 | 沿用 stage 定义，落库改到 `stage_attempts` |
| `attempt.rs` | 386 | 沿用重试逻辑，落库改到 `stage_attempts` |
| `queue.rs` | 44 | 沿用，`jobs` 表扩展列 |
| `manual.rs` | 56 | 改造：人工笔记进 `note_revisions` |
| `models.rs` (src-tauri) | 665 | 改根路径 + 状态机 + 租约 |
| `lib.rs` | 57 | 导出面扩展 |

**没有一个是完全重写。** 这是这次设计的一个重要结论：现有实现的骨架是对的，问题集中在**位置**（模型在库内）**与粒度**（业务数据在 JSON 里）。

## 8. 性能边界

**[事实]** 单节课实测的最大数据量：

```
speaker_segments   1190 段
transcript_segments 193 段（含词级 JSON）
notes                84 条
summary              27 条
录音               89–112 MB
```

据此估算一个 100 节课的库：

| 表 | 行数 | 说明 |
|---|---|---|
| `lessons` | 100 | |
| `transcript_segments` | 19,300 | 平均 193/课 |
| `speaker_segments` | 119,000 | 平均 1190/课 |
| `notes` | 8,400 | |
| `stage_attempts` | 数万 | 每次重试一行 |

**十万行量级，SQLite 完全胜任**。需要索引的是 `(revision_id, start_ms)` 与 `(lesson_id, stage, started_at)`——已在 Schema 中。

**真正会慢的是**：一次性加载某节课全部 speaker 段（1190 行）用于渲染。这个用分页或虚拟滚动解决，不是数据库问题。

## 9. 优先级落地检查

任务书给定：**数据安全 > 数据正确性 > 可恢复性 > 可维护性 > 性能 > 存储空间优化**。

逐条验证本设计没有违背：

| 优先级 | 本设计的选择 | 是否违背 |
|---|---|---|
| 数据安全第一 | 对象文件按 Library 分布（可整目录备份），不追求全局共享 | 否，放弃了空间优化 |
| 数据正确性第二 | 内容寻址 + SHA-256 校验 + 只增不改的历史 | 否 |
| 可恢复性第三 | 备份含全部历史，GC 默认关闭，迁移前强制快照 | 否 |
| 可维护性第四 | 28 张表而非 48 张，不为假想需求建表 | 否 |
| 性能第五 | 单写者 + WAL，接受排队 | 否 |
| 空间优化最后 | 去重与硬链接是**附带收益**，不是设计目的 | 否 |

**一处需要盯住**：去重（第 6 优先级）的收益最大（175 MB），容易让人把它当成主要目标而牺牲前五项。文档里每次提到去重都同时说明"不得因此丢失版本"。

## 10. 阅读顺序

给不同读者的建议：

| 你想知道 | 读 |
|---|---|
| 整体为什么这么设计 | 本文 + ADR |
| 表怎么建 | database-schema-2.1.md + schema-2.1.sql |
| 文件怎么存、坏了怎么办 | object-artifact-store-2.1.md |
| 模型怎么管 | global-model-store-2.1.md |
| 我的现有数据怎么办 | legacy-migration-2.1.md |
| 路径都放哪 | storage-directory-contract-2.1.md |
| 备份怎么保证一致 | backup-recovery-2.1.md |
| 要改哪些代码、什么顺序 | storage-implementation-roadmap-2.1.md |
| 还没定的事 | storage-open-decisions-2.1.md |
