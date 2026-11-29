# Backup & Recovery 2.1

- **状态**：Q23 已定（子集导出）；范围细节依赖 Q2，保留策略依赖 Q7
- **上游**：[`ADR-Storage-2.1.md`](./ADR-Storage-2.1.md) 决策 2
- **基线**：`main@9127e5a`

---

## 1. 范围（决策 2 的落地）

### 1.1 必须包含

| 类别 | 内容 | 来源 |
|---|---|---|
| 数据库 | 一致性快照 | `create_database_snapshot` |
| 原始素材 | 全部 `objects/`（去重后每份一份） | `<Library>/objects/` |
| 历史版本 | `asset_versions` 引用的全部对象 | 含被替换的旧版本 |
| 课堂数据 | `lessons` / `courses` / `lesson_assets` | 数据库 |
| 笔记 | `note_revisions` / `notes`（含 AI 与人工） | 数据库 |
| 转录 | `transcript_revisions` / `transcript_segments` | 数据库 |
| 说话人 | `speaker_segments` | 数据库 |
| Artifact | `artifacts/` + `artifact_refs` | 文件 + 数据库 |
| 证据关联 | `notes.source_ref` / `stage_results` | 数据库 |
| Workflow | `jobs` / `stage_attempts` | 数据库 |
| 删除记录 | `removed_lessons` | 数据库 |
| 模型需求 | `model_catalog` + `model_installations` 的**元数据** | 数据库 |

### 1.2 必须排除

| 类别 | 理由 |
|---|---|
| 模型权重（14.5 GB） | 可重新下载，且体积远超课堂数据 |
| `derived/`（波形、页面图） | 可从原始素材重新生成 |
| `cache/` | 同上 |
| `staging/` | 是进行中的临时状态 |
| `*.partial` | 同上 |
| API Key 等凭据 | 安全要求 |

**凭据的处理**：备份里的 `app_settings` 表可能含敏感配置。备份时**白名单**导出，只保留 `schema.family`、`storage.*`、`backup.*` 等非敏感键。API Key 只存在独立的凭据文件（不进备份），恢复后需重新填写。

### 1.3 外部引用的处理（Q2 未决）

**[事实]** `source.rs:67-80` 支持外部引用：只记 `{path, size, sha256, storage: "external"}`，文件不在库内。

| 方案 | 备份是否完整 | 备份大小 | 用户预期 |
|---|---|---|---|
| A. 自动复制进来 | 完整 | 可能增大 | 备份出来能独立恢复 |
| B. 只记告警 | **不完整** | 不变 | 恢复后缺少文件 |

**无论选哪个，Manifest 都必须明确标记**，不能在恢复报告里含糊。任务书原文："对于没有实际纳入备份的外部文件，必须在 Manifest 和恢复报告中明确标记，不能宣称备份完整。"

## 2. 一致性：一个因为内容寻址而变简单的问题

### 2.1 原始难题

数据库和文件系统没有共同的事务。备份中途：

- 数据库有记录，文件还没复制 → 备份里的引用指向缺失文件
- 文件已复制，数据库还没记录 → 备份里有多余文件（无害）
- GC 删掉一个正在被备份引用的对象 → 备份不完整

### 2.2 为什么不可变对象让它变简单

**对象一旦发布就永不修改**（内容寻址的直接结果）。所以：

```
T0  数据库快照（瞬间完成，consistency via SQLite backup API）
     ↓  此刻才知道"要备份哪些对象"
T1  遍历这个对象清单，逐个复制
     ↓  在这期间：
        - 新对象被创建  → 不在清单里，不需要复制（快照不知道它们）
        - 旧对象被 update → 不可能，对象不可变
        - 旧对象被 GC    → 唯一真实的威胁
```

**结论：备份期间只需要阻止 GC，不需要暂停写入。**

这是内容寻址带来的额外好处，值得写清楚——否则实现者会以为要"锁整个库"。

### 2.3 备份协议

```
①  进入备份模式
      app_settings: backup.running = <backup_id>
      GC 检测到该标记时立即放弃本轮清理

②  数据库快照 + 子集导出（Q23 = A）
      create_database_snapshot(db, <backup>/database/global.db)
         → 全局一致性快照，脱离 WAL
      export_library_subset(global.db, library_id, <backup>/database/library.db)
         → 按外键顺序只导出该 Library：libraries → courses → lessons →
           objects → assets → asset_versions → lesson_assets → notes →
           transcript → artifacts → jobs → stage_attempts
         → 被多个 Library 共享的对象一并写入，否则引用断裂
      → 两个文件都做 PRAGMA integrity_check

③  读**子集**快照，得出对象清单
      SELECT sha256, byte_size FROM objects
      UNION asset_versions / artifacts / backup_objects 的引用

④  逐对象复制
      源：<Library>/objects/sha256/xx/hash
      目标：<backup>/objects/sha256/xx/hash
      复制后立即校验 SHA-256
      已存在于目标（多库场景）→ 跳过

⑤  写 manifest.json

⑥  校验
      逐对象 hash 复算
      PRAGMA foreign_key_check on snapshot
      PRAGMA integrity_check on snapshot

⑦  退出备份模式
      app_settings: backup.running = null
      backup_sets.state = 'verified'（或 'corrupt'）
```

**关键点**：第 ③ 步读的是**快照**，不是活库。这样即使活库在备份期间新增了课堂，备份仍是 T0 时刻的一致状态。

### 2.4 备份期间的写入

允许。理由：

- 快照已经固定了 T0 的数据库状态
- 新对象不在清单里，不会被复制
- 引用关系由快照决定，与活库无关

**唯一需要阻止的是 GC**，见第 ① 步。

### 2.5 GC 与备份的互锁

```rust
// GC 开始前
if app_settings.get("backup.running").is_some() {
    return Ok(/* 跳过本轮 */);
}

// 备份开始前
if storage_operations.contains_pending_gc() {
    return Err("有进行中的清理，请稍后再备份");
}
```

**两把锁互相检查**，避免"GC 正在删 / 备份正在复制"的竞态。

## 3. Manifest 格式

```json
{
  "schema": "2.1",
  "created_at": "2026-11-29T14:30:00+08:00",
  "app_version": "2.1.0",
  "library": {
    "id": "lib-uuid",
    "name": "主库",
    "root_path": "C:\\Users\\Jim\\Documents\\录音"
  },
  "database": {
    "path": "database/classroom.db",
    "sha256": "…",
    "byte_size": 364544,
    "user_version": 5,
    "integrity": "ok"
  },
  "objects": {
    "count": 11,
    "total_bytes": 339000000,
    "items": [
      {"sha256": "204eaa4e…", "bytes": 89100000, "path": "objects/sha256/20/204eaa4e…"}
    ]
  },
  "artifacts": {
    "count": 3,
    "items": [{"id": "…", "path": "artifacts/….json"}]
  },
  "models_required": [
    {"id": "qwen3-asr-1.7b", "revision": "2025-09", "role": "asr",
     "sha256": "…", "source_url": "…", "byte_size": 4592000000}
  ],
  "external_refs": [
    {"asset_id": "…", "path": "D:\\外部\\录音.mp3",
     "sha256": "…", "included": false,
     "warning": "原文件未纳入备份，恢复后需重新关联"}
  ],
  "excluded": {
    "models": "模型权重不含在备份内，恢复后需重新下载",
    "derived": "波形与页面图可从原始素材重新生成",
    "cache": "处理缓存可再生"
  },
  "counts": {
    "lessons": 4,
    "courses": 2,
    "assets": 11,
    "notes": 260,
    "transcript_segments": 193,
    "speaker_segments": 1190
  }
}
```

**`counts` 是恢复后比对的基准**。少了任何一项都说明备份不完整。

**`external_refs` 的 `included: false`** 是任务书要求的"明确标记"。

## 4. 保留策略（Q7 未决）

### 4.1 建议方案

| 类型 | 保留 | 说明 |
|---|---|---|
| 自动备份（每日） | 最近 7 个 | 覆盖一周误操作 |
| 自动备份（每周） | 最近 4 个 | 覆盖一个月 |
| 手动备份 | 不自动删 | 用户自己命名，自己管理 |
| 迁移前备份 | **永久** | 兜底，不删 |
| 版本升级前 | 最近 3 个 | |

**为什么保留"迁移前"永久**：迁移是不可逆的（Contract 之后旧 JSON 没了）。这个备份是唯一的退路。

### 4.2 增量还是全量

| | 全量 | 增量 |
|---|---|---|
| 实现复杂度 | 低 | 高（要跟踪链） |
| 恢复复杂度 | 低（一个目录） | 高（要按顺序应用） |
| 空间 | 大 | 小 |
| 损坏影响 | 只坏这一个 | 链上任一环坏，之后全废 |
| 适用 | **建议** | 库很大时 |

**建议先做全量**。理由：任务书把"可恢复性"排在"存储空间优化"之前。增量备份的链式依赖是恢复失败的主要来源。

以当前数据量（339 MB 去重后），7 个全量备份 = 2.4 GB，可接受。

### 4.3 校验

- 每次备份完成后立即 `integrity_check` + 逐对象 hash
- **定期复检**：每 N 天对最旧的备份做一次完整校验（防静默损坏）
- 校验失败 → `backup_sets.state = 'corrupt'` + UI 报警

## 5. 恢复

### 5.1 恢复到哪里

**默认恢复到新目录**，不覆盖正在使用的 Library。

```
选项：
  ○ 恢复到新目录（推荐）
      路径：[选择…]
  ○ 替换现有 Library（危险，需二次确认）
      目标：[下拉选择]
```

**为什么默认新目录**：覆盖式恢复一旦中途失败，用户既没有旧的也没有新的。

### 5.2 恢复流程

```
①  读 manifest.json
      → 校验 schema 版本（更高版本拒绝）
      → 校验每个对象的 hash

②  恢复到新目录
      数据库 → <target>/database/classroom.db
      对象   → <target>/objects/sha256/xx/hash

③  完整性检查
      PRAGMA integrity_check
      PRAGMA foreign_key_check
      逐对象 hash 复算
      行数对照 manifest.counts

④  Schema 迁移
      若备份的 user_version < 当前 → 走正常迁移流程
      若 > 当前 → 拒绝，提示升级应用

⑤  模型检查
      读 manifest.models_required
      查本机 model_installations
      → 全部 ready      → 继续
      → 有缺失          → 列出，提供"一键下载"或"稍后处理"

⑥  外部引用检查
      遍历 external_refs
      → 文件存在且 hash 匹配 → OK
      → 缺失                 → 标记，UI 提示重新关联

⑦  人工修订检查
      count(note_revisions where origin='human') vs manifest
      → 不等 → 警告

⑧  登记到数据库
      libraries 表新增一行（state = 'online'）
      backup_sets 记录这次恢复
```

### 5.3 跨电脑恢复

同一个备份拿到另一台机器：

- 对象路径是**相对**的，不依赖原机器盘符 ✓
- 数据库里的 `object_locations.relative_path` 是相对路径 ✓
- **但** `external_refs` 里的绝对路径会失效 → 明确提示

**这是 2.1 相较现状的改进**：**[事实]** 现在 lesson JSON 里存的是绝对路径 `C:\Users\Jim\...`，跨机器恢复后全部失效。

### 5.4 恢复后的验证报告

必须输出，不能只显示"恢复成功"：

```
恢复完成
  课堂        4 节       ✓ 与备份一致
  资料        11 份      ✓ 与备份一致
  笔记        260 条     ✓ 与备份一致
  转录段      193 段     ✓ 与备份一致
  说话人段    1190 段    ✓ 与备份一致

需要处理：
  ⚠ 模型缺失 2 个
      qwen3-asr-1.7b 2025-09      [下载]
      faster-whisper-large-v3     [下载]
  ⚠ 外部引用 1 个未纳入备份
      D:\外部\录音.mp3            [重新关联]
```

## 6. 备份损坏检测

| 损坏类型 | 检测方式 | 何时发现 |
|---|---|---|
| 数据库文件损坏 | `integrity_check` | 备份时 + 恢复时 |
| 单个对象损坏 | 逐对象 SHA-256 | 备份时 + 恢复时 |
| Manifest 缺失 | 打开时检查 | 恢复时 |
| Manifest 与内容不符 | `counts` 与 `objects` 实际数量比对 | 恢复时 |
| 备份目录被部分删除 | 遍历 manifest 清单，逐个 stat | 恢复时 |

**定期复检**（建议每周一次，后台）：对最旧的备份跑一遍完整校验。损坏则标记并提示用户。

## 7. 与现有实现的对照

**[事实]** 现有 `library_backup.rs:26`：

```rust
pub fn backup_library(db: &Connection, root: &Path, destination: &Path) -> Result<()>
```

注释明确写："The caller must prevent mutations of the library's files and records for the entire call."

2.1 的改动：

| 项 | 现状 | 2.1 |
|---|---|---|
| 备份期间的写 | 调用方必须完全阻止 | **允许写入**，只阻止 GC |
| Manifest | 无 | 有（含 counts / models / external） |
| 模型需求 | 不记录 | 记录 |
| 外部引用 | 不处理 | 明确标记 |
| 对象去重 | 按目录复制（会带上重复） | 按内容清单复制（天然去重） |
| 恢复验证 | 有基础校验 | 完整报告 |

**"允许写入"是关键设计变化**，来自内容寻址的不可变性。

## 8. 验证计划

| 项 | 方法 | 通过标准 |
|---|---|---|
| 快照一致性 | 备份时并发写入新课堂 | 备份里没有新课堂，但引用全部可解析 |
| WAL 一致性 | 备份期间有未 checkpoint 的事务 | 快照可独立打开，数据完整 |
| GC 互锁 | 备份时触发 GC | GC 跳过本轮 |
| 中断恢复 | 备份到一半杀进程 | 部分备份标 `building`，不误认为有效 |
| 对象损坏 | 手工改一个字节 | 恢复时检测到并指出具体文件 |
| 跨机器恢复 | 备份拷到另一台机器 | 对象路径全部有效 |
| 缺失模型 | 恢复到无模型的机器 | 明确列出缺失清单 |
| 外部引用 | 备份中含 external | manifest 标记 `included: false` |

## 9. 未决

| # | 问题 | 影响 |
|---|---|---|
| Q2 | 外部引用是否纳入备份 | §1.3 |
| Q7 | 保留策略（N 个恢复点，全量 vs 增量） | §4 |
| Q18 | 定期复检的频率与是否后台执行 | §6 |
