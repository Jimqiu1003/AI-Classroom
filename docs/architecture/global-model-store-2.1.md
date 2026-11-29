# Global Model Store 2.1

- **状态**：可用（迁移方式依赖 Q3）
- **上游**：[`ADR-Storage-2.1.md`](./ADR-Storage-2.1.md) 决策 3
- **基线**：`main@9127e5a`

---

## 1. 现状审计

**[事实]** 模型管理实现在 `apps/desktop/src-tauri/src/models.rs`（665 行），目录与状态如下：

| 项 | 位置 | 行号 |
|---|---|---|
| 模型根 | `root.join("models")` ← **`root` 是课堂库根** | `219` |
| Manifest | `models/.classroom-model.json` | `18` |
| 下载队列 | `models/.downloads` | `220` |
| 多版本 | `models/.versions/<id>/<version>` | `214` |
| 激活指针 | `models/.active` | `513` |
| 校验 | `verify_installed(installed, manifest)` | `318` |
| 断点续传 | `transfer(root, manifest, pause: &AtomicBool)` | `277` |
| 版本判定 | `version_ok(version)` | `113` |
| 路径逃逸防护 | `relative_model_path(path)` | `123` |
| 符号链接拒绝 | `is_link(metadata)` | `159` |

**已经做对的事**（2.1 不重写）：

1. **多版本共存** —— `.versions/<id>/<version>` 天然支持并存，升级不会覆盖旧版本。
2. **断点续传** —— `transfer` 接受 `pause: &AtomicBool`，可以中途暂停。
3. **完整性校验** —— `verify_installed` 逐文件比对。
4. **路径逃逸防护** —— `relative_model_path` 拒绝 `..`，`is_link` 拒绝符号链接（防目录穿越）。
5. **下载队列持久化** —— `.downloads` 下的 json 文件即队列，崩溃后仍能续。

**唯一的根本问题**：

```rust
// models.rs:219
directory(&root.join("models"))?;
```

`root` 是课堂库路径。所以：

- **[事实]** 当前库 `C:\Users\Jim\Documents\录音` 里有 **14.5 GB** 模型
- 新建一个库 → 重新下载 14.5 GB
- 备份一个库 → 要处理 14.5 GB（当前 `backup_library` 已排除 `models`，所以备份是残的：还原后模型缺失且**没有任何记录告诉用户缺了什么**）

## 2. 目录契约

```
<app_local_data_dir>\models\                ← 默认根（可由用户改）
├── .classroom-model.json                  # 全局 Manifest
├── .versions/
│   ├── qwen3-asr-1.7b/
│   │   ├── 2025-09/
│   │   └── 2025-11/                       # 多版本共存
│   └── faster-whisper-large-v3/
│       └── 2025-06/
├── .downloads/                            # 下载队列与 .partial
├── .active                                # 当前激活映射
└── runtimes/                              # Python / FFmpeg（与权重分离）
    ├── python-3.12.7/
    └── ffmpeg-7.1/
```

**与 Library 完全无关**。切换 Library 不触发任何模型操作。

**`runtimes/` 的定位**（统一措辞）：**物理位置在 `models/runtimes/`，逻辑上独立管理，统计时单列**。

- 物理上放在模型根下，是为了让"自定义模型根"顺带迁移运行时（否则用户换了盘，Python 还留在旧盘）
- 逻辑上它是独立子系统：卸载模型不会碰它，升级 Python 不影响权重
- UI 的存储总览里单列「运行环境」一行，不混进「模型」


## 3. 生命周期状态机

任务书要求"Model Installed ≠ Model Ready ≠ Model Runtime Tested"，并给出状态机。五态落地：

```
                ┌──────────┐
                │ declared │  目录里有，但本机没有
                └────┬─────┘
                     │ 开始下载
                ┌────▼────────┐
                │ downloading │  有 .partial，可暂停/续传
                └────┬────────┘
                     │ 文件全部到位
                ┌────▼───────┐
                │ installed  │  文件在，但未校验
                └────┬───────┘
                     │ SHA-256 全部匹配
                ┌────▼──────┐
                │ verified  │  字节可信，但没跑过
                └────┬──────┘
                     │ 实际加载 + 一次推理成功
                ┌────▼─────┐
                │  ready   │  可用
                └──────────┘

任一环失败 → failed（可从上一个成功态重试）
```

### 3.1 每一态的实际含义

| 状态 | 磁盘 | 数据库 | 能否用于任务 |
|---|---|---|---|
| `declared` | 无 | `model_catalog` 有，`model_installations` 无 | 否 |
| `downloading` | `.downloads/<id>-<ver>.partial` | `state='downloading'` | 否 |
| `installed` | `.versions/<id>/<ver>/` 完整 | `state='installed'` | **否**（可能被中间人替换） |
| `verified` | 同上 | `state='verified'` + `verified_at` | **否**（可能加载失败，如 CUDA 版本不匹配） |
| `ready` | 同上 | `state='ready'` + `ready_at` | **是** |
| `failed` | 部分或完整 | `state='failed'` + `error` | 否 |

**"installed 不等于可用"是这张表的全部意义**。现实中三种失败都见过：

- 文件下完了，但 sha256 不匹配（CDN 传了旧版本）
- 校验过了，但加载时 CUDA 运行时版本不对
- 加载过了，但推理第一句就崩（量化格式不兼容）

只有跑通一次推理，才算 `ready`。

### 3.2 状态转换的实现约束

```rust
// 只允许向前，或跳到 failed
const ALLOWED: &[(State, State)] = &[
    (Declared, Downloading), (Declared, Failed),
    (Downloading, Installed), (Downloading, Failed),
    (Installed, Verified), (Installed, Failed),
    (Verified, Ready), (Verified, Failed),
    (Failed, Declared), (Failed, Downloading),   // 重试
    // ready 可以回 failed：运行中发现损坏
    (Ready, Failed),
];
```

**不允许直接 `installed → ready`**。跳步一律拒绝，并记录到 `storage_operations` 以便排查。

## 4. Manifest

沿用现有的 `.classroom-model.json` 格式，2.1 增加字段：

```json
{
  "schema": 2,
  "models": [
    {
      "id": "qwen3-asr-1.7b",
      "revision": "2025-09",
      "role": "asr",
      "display_name": "Qwen3 ASR 1.7B",
      "byte_size": 4592000000,
      "sha256": "…",
      "source_url": "…",
      "runtime_hint": "python>=3.12, cuda>=12.1 | cpu",
      "files": [
        {"path": "model.safetensors", "sha256": "…", "bytes": 4380000000},
        {"path": "config.json", "sha256": "…", "bytes": 1200}
      ]
    }
  ]
}
```

**`files` 数组是新增的**：现有实现只校验整目录，逐文件 hash 能定位"哪个文件坏了"，重下时只补那一个。

**`runtime_hint`** 记录运行要求，在 `verified → ready` 之间做前置检查（CUDA 版本、Python 版本）。

## 5. 下载与校验

### 5.1 断点续传（沿用）

现有 `transfer` 的实现要点（`models.rs:277`）：

- 写 `.partial`
- 支持 `pause` 信号
- 完成后 rename 到 `.versions/`

2.1 只加两点：

1. **边下边算 SHA-256**，避免下完再读一遍 4 GB。
2. **磁盘空间预检**：所需 = 剩余文件大小 × 1.05。不足直接 `failed`，附上"需要 X GB，可用 Y GB"——现在是下到一半才失败。

### 5.2 校验失败的处理

```
sha256 不匹配
  → 删除 .partial
  → state = failed, error = "checksum mismatch at file N"
  → 保留已成功的文件（续传时跳过）
```

**不要静默重下**。用户需要知道"这个源可能有问题"，否则会看到反复下载同样的字节。

## 6. 激活与回退

### 6.1 激活

`.active` 是 id → revision 的映射：

```json
{"asr": {"id": "qwen3-asr-1.7b", "revision": "2025-09"}}
```

**激活必须先检查 `state = 'ready'`**。现在的实现没有这个检查——一个 `installed` 但未校验的模型也可能被激活。

### 6.2 回退

回退 = 把 `.active` 指回旧 revision。因为旧版本目录还在（多版本共存），**回退是瞬间的**，不需要重新下载。

这是现有实现已经做对的地方，2.1 保持。

### 6.3 激活失败时的自动回退

```
激活 B（新版本）
  → 加载失败
  → 自动切回 A（上一个 ready 版本）
  → 记录 stage_attempts: error_class = "activation_failed"
  → UI 提示"新版本无法加载，已退回旧版本"
```

**不要因为激活失败就让应用不可用**。

## 7. 使用租约

任务书要求"模型使用租约""安全卸载""不能因为升级一个模型而破坏正在运行的课堂任务"。

### 7.1 机制

```sql
-- 任务开始
INSERT INTO model_usage_refs(model_id, model_revision, holder)
VALUES ('qwen3-asr-1.7b', '2025-09', 'job-abc123');

-- 任务结束（成功或失败都释放）
UPDATE model_usage_refs SET released_at = datetime('now')
WHERE holder = 'job-abc123';
```

### 7.2 卸载前置检查

```sql
SELECT count(*) FROM model_usage_refs
WHERE model_id = ? AND model_revision = ? AND released_at IS NULL;
```

非零 → 拒绝卸载，提示"有 N 个任务正在使用"。

### 7.3 进程崩溃时的租约泄漏

任务进程被 kill，`released_at` 永远不会写。

**处理**：租约带 `holder`，启动时清理不存在对应 `jobs` 行的租约：

```sql
UPDATE model_usage_refs SET released_at = datetime('now')
WHERE released_at IS NULL
  AND holder NOT IN (SELECT id FROM jobs WHERE state IN ('queued','running'));
```

**这是必要的，否则崩溃一次就永远卸不掉模型。**

## 8. 与备份的关系

**[决策]** 备份不含模型权重，但必须记录需求。

`backup_sets.manifest_json` 里：

```json
{
  "models_required": [
    {"id": "qwen3-asr-1.7b", "revision": "2025-09",
     "sha256": "…", "source_url": "…", "role": "asr"},
    {"id": "faster-whisper-large-v3", "revision": "2025-06", …}
  ]
}
```

### 8.1 恢复后的检查

恢复流程的固定一步：

```
读 backup manifest → 查 model_installations
  → 全部 state = ready ？→ 继续
  → 有缺失 → 列出缺失清单
            → 提供"一键下载缺失模型"
            → 允许"先跳过，稍后处理"
```

**不允许**在模型缺失时静默继续——用户会看到一个功能奇怪地不可用而不知道为什么。

## 9. 迁移现有 14.5 GB

**[事实]** 当前模型在 `C:\Users\Jim\Documents\录音\models\`，共 14.5 GB（Qwen3-ASR 4.38 + faster-whisper 2.88 + ForcedAligner 1.71 + diarization 0.03 + worker-env 5.50）。

**Q3 未决**：移动还是复制后校验再删。

### 9.1 方案对比

| | 移动（`fs::rename`） | 复制后校验再删 |
|---|---|---|
| 耗时 | 秒级（同卷） | 分钟级（14.5 GB） |
| 临时空间 | 0 | 14.5 GB |
| 中断风险 | 中断后位置不明 | 中断后原文件完好 |
| 跨卷 | 变慢（Win32 无跨卷 rename） | 相同 |

### 9.2 建议（待确认）

**同卷用移动，跨卷用复制**。判定依据 `GetVolumePathName` 比较源和目标所在卷。

无论哪种，**迁移前必须**：

1. 记录源目录的完整文件清单 + hash 到 `storage_operations.detail`
2. 迁移后逐文件校验
3. 校验通过才删除源（复制方案）
4. 失败时原位置保持可用

### 9.3 兼容期

迁移后旧位置可能还有残留（比如 `worker-env` 里的 Python）。**读取逻辑要能在旧位置找到就先用旧的**，避免"迁移一半应用就打不开"。

## 10. 自定义根目录

**[决策]** 支持用户自定义 Model Root。

```
设置 → 存储 → 模型位置
  当前：C:\Users\Jim\AppData\Local\AI Classroom\models  (14.5 GB)
  [更改…]  [校验完整性]  [清理未使用版本]
```

更改时的规则：

1. 新目录必须**不是**任何 Library 的子目录（防止被 Library 备份带走）
2. 新目录必须有足够空间（预检）
3. 提供"移动"与"仅切换（旧目录保留）"两个选项
4. 切换后旧目录**不自动删除**，提示用户手动清理

## 11. 验证计划

| 项 | 方法 | 通过标准 |
|---|---|---|
| 多版本共存 | 装 v1，再装 v2 | 两个目录都在，`.active` 指向其一 |
| 断点续传 | 下载到 50% 杀进程 | 重启后从 50% 继续，不重头下 |
| 校验拦截 | 手工改一个字节 | `failed`，error 指出具体文件 |
| 状态机跳步 | 直接 installed → ready | 拒绝并记录 |
| 租约保护 | 任务运行中卸载 | 拒绝，提示占用数 |
| 租约泄漏 | kill 任务进程 | 重启后租约被清理，可卸载 |
| 激活回退 | 激活坏模型 | 自动退回旧版本，应用仍可用 |
| 跨库共享 | 建第二个 Library | 不触发任何下载 |

## 12. 未决

| # | 问题 | 影响 |
|---|---|---|
| Q3 | 迁移方式（移动 vs 复制） | 停机时间与临时空间 |
| Q13 | 是否允许多个 Model Root 并存 | 现设计为单一根，切换即迁移 |
| Q14 | `runtimes/` 是否也随 Model Root 移动 | 若是，切换根目录会连带影响 Python 环境 |
