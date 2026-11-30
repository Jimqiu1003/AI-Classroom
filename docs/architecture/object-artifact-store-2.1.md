# Object & Artifact Store 2.1

- **状态**：已定稿（Q5 = 每 Library 独立）
- **上游**：[`ADR-Storage-2.1.md`](./ADR-Storage-2.1.md)、[`database-schema-2.1.md`](./database-schema-2.1.md)
- **基线**：`main@9127e5a`

---

## 1. 三层模型

```
Object      物理事实：磁盘上这份字节，SHA-256 是多少
            ↓ 可以一对多（同一内容被多个资产引用）
Asset       逻辑事实：用户以为的"一份资料"，它的名字是什么
Artifact    派生事实：由 AI 从资产产出的不可变结果
```

三者的差异不是命名洁癖，而是它们**生命周期不同**：

| 层 | 谁创建 | 何时删除 | 能否修改 |
|---|---|---|---|
| Object | 导入 / 转码 / 生成 | 零引用且用户确认 | 不能（内容即身份） |
| Asset | 用户导入 | 课堂删除 + 用户确认 | 不能改 id，可换版本 |
| Artifact | AI 生成 | 所属课堂删除 | 不能（hash 即身份） |

**[事实]** 现状：`assets` 与 `artifacts` 都不按内容寻址。资产路径是 `assets/audio/<lesson_id>/<asset_id>.mp3`（见 lesson JSON 的 `path` 字段），artifact 已经是内容寻址（`artifact.rs:12` 的 `publish_artifact` 返回 hash）。所以 2.1 要做的是**把 artifact 已证明可行的模式推广到 asset**。

## 2. 内容寻址

### 2.1 路径规则

```
<library_root>/objects/sha256/<前2位>/<完整64位hex>
```

例：

```
C:\Users\Jim\Documents\录音\objects\sha256\20\204eaa4edb4c3dcc...mp3
C:\Users\Jim\Documents\录音\objects\sha256\e1\e1d57268db6890ae...mp3
```

**两级目录（前 2 位）的理由**：单个目录放几万个文件时，Windows 的目录枚举会明显变慢。256 个子目录把每目录文件数压到 1/256。

**不带扩展名的理由**：扩展名是**表现层属性**，不是内容属性。同一份字节用 `.mp3` 还是 `.MP3` 存在不改变其内容。扩展名记在 `assets.media_kind` 与 `object_locations` 查询路径里，需要时从 `assets.display_name` 取。

> **例外**：为了让用户直接打开文件时不困惑，实现时可以在路径上追加扩展名（`<hash>.mp3`），但**唯一标识永远是 hash 部分**。两种方案二选一，写在实现 PR 里。本文按"不带扩展名"描述。

### 2.2 收益（基于实测）

**[事实]** 当前库 `C:\Users\Jim\Documents\录音`：

```
assets/  13 个文件，514.2 MB
其中重复：175.12 MB（34%）
  5468f0b6….mp3 ≡ e9a5ff90….mp3   (204EAA4E…, 89.10 MB)
  332f7e1f….mp3 ≡ f3fee1d7….mp3   (E1D57268…, 86.02 MB)
```

改成内容寻址后，这两组各只存一份，**立即回收 175 MB**。

### 2.3 三个必须守住的约束

任务书明确要求"不得因为去重而丢失版本"。实现时：

1. **`assets.id` 不变**。旧 id 是 UUID，用户数据、`lesson_assets`、历史 artifact 全都引用它。去重改变的是「id → 内容」的映射，不是 id 本身。
2. **`asset_versions` 只增不改**。换一份资料是新增一行，不是更新 `current_sha` 了事。
3. **零引用才可回收**。GC 的判定必须同时看：`assets.current_sha`、`asset_versions.object_sha`、`artifacts.object_sha`、`backup_objects.object_sha`、正在进行的 `storage_operations.target`。

## 3. 写入流程

任务书要求的 9 步，对应到具体实现：

### 3.1 完整时序

```
①  创建 storage_operations 行（state = pending）
        ↓
②  写入 staging：<library_root>/staging/<op_id>.partial
        ↓
③  边写边算 SHA-256（不二次读盘）
        ↓
④  objects 表查 hash 是否存在
        ├─ 存在 → ⑤ 验证已有对象（stat 大小 + 抽样校验）
        │           ├─ 一致  → ⑦ 直接复用，跳过发布
        │           └─ 不一致 → 标 corrupt，走 ⑥ 重新发布
        └─ 不存在 → ⑥ 原子发布
        ↓
⑥  原子发布：fs::rename(staging, objects/sha256/xx/hash)
        ↓
⑦  数据库事务：INSERT objects / object_locations / asset_versions
        ↓
⑧  COMMIT
        ↓
⑨  storage_operations.state = committed
```

### 3.2 现有实现可直接沿用的部分

**[事实]** `crates/storage/src/source.rs:95-116` 已经做对了关键的三步：

```rust
let mut output = OpenOptions::new()
    .write(true).create_new(true).open(&partial)?;   // 第二/三步：独占创建 staging
let size = io::copy(&mut input, &mut output)?;        // 边写边计数
output.sync_all()?;                                   // 落盘，不只落缓存
drop(output);
let (_, hash) = fingerprint(&partial)?;               // 读回算 hash
fs::hard_link(&partial, &dest)?;                      // 第六步：发布（硬链接 = 原子）
fs::remove_file(partial)?;                            // 清理
```

三个细节值得保留：

1. **`create_new(true)`** —— 目标存在就失败，不会被另一个进程的残留文件覆盖。
2. **`sync_all()`** —— Windows 上 `File::sync_all` 会 `FlushFileBuffers`，保证数据真的在盘上。
3. **`hard_link` + `remove` 而不是 `rename`** —— 在 Windows 上 `fs::rename` 对已存在目标的行为依版本而异；`hard_link` 在目标已存在时明确失败，`remove_file` 清理临时名。这比 `rename` 更可预测。

**2.1 改为直接写入最终路径**（因为 hash 已知，不需要再 rename）：

```
写入 staging → sync → 算 hash → 目标 = objects/sha256/xx/hash
→ 若目标已存在：验证后丢弃 staging
→ 若不存在：hard_link(staging, 目标) + remove(staging)
```

### 3.3 崩溃恢复矩阵

任务书要求"必须设计崩溃恢复机制"。逐点覆盖：

| 崩溃点 | 磁盘 | 数据库 | 恢复动作 | 数据是否丢失 |
|---|---|---|---|---|
| ② 写 staging 中途 | `staging/<op>.partial` | `storage_operations: pending` | 启动时删 `.partial`，标记 `aborted` | 否（原文件未动） |
| ③ 算 hash 中途 | 同上 | 同上 | 同上 | 否 |
| ⑥ 发布前 | `.partial` 完整 | `pending` | 可续：算 hash 后继续发布 | 否 |
| ⑥ 发布后、⑦ 前 | 正式文件存在 | `pending`，无 objects 行 | 按 op 记录重建 objetos 行 | **是孤儿文件**，需补记录 |
| ⑦ 中、⑧ 前 | 正式文件存在 | 事务未提交 | 回滚 → 文件成孤儿 | 同上 |
| ⑧ 后、⑨ 前 | 正式文件存在 | 记录已提交 | 标记 `committed` | 否 |

**孤儿文件是唯一真实的回收场景**：文件在盘上但库里没记录。启动时扫描 `objects/sha256/`，与 `objects` 表比对，把差异列入 GC 候选——**不自动删**，进 Dry Run 列表。

**反向孤儿**：库里有记录但文件不见（外置盘拔了）。由 `object_locations.state = 'missing'` 表达，打开课堂时检测并提示。

### 3.4 Windows 特有行为

任务书要求"必须考虑 Windows 文件系统行为"。逐项：

| 现象 | 原因 | 应对 |
|---|---|---|
| **原子重命名** | `MoveFileEx(MOVEFILE_REPLACE_EXISTING)` 在同卷内是原子的；跨卷不是 | 同一 Library 内 staging 与 objects 同卷，天然原子 |
| **文件被占用** | 杀毒软件正在扫描刚写的文件 | `hard_link` 不需要独占目标；失败时退避重试 3 次（100/300/900ms） |
| **文件锁** | 另一个进程打开了音频在播放 | 发布新版本不触碰旧对象（旧对象是独立文件），所以不冲突 |
| **杀毒软件干预** | 实时扫描会短暂持有句柄 | 见上；另外 `sync_all` 后再发布，减少"文件不完整"的误报 |
| **强制退出** | `partial` 残留 | 启动时按 `storage_operations` 清单清理 |
| **磁盘空间不足** | `io::copy` 中途返回 `ERROR_DISK_FULL` | 写入前预检剩余空间（需求 = 文件大小 × 1.05）；失败时 `aborted` + 提示 |
| **SQLite 提交失败** | 磁盘满 / 库被锁 | 文件已发布但记录未写 → 孤儿，下次启动补记录或进 GC 候选 |
| **路径超过 260 字符** | Win32 传统路径限制 | 应用清单声明 `longPathAware`，或用 `\\?\` 前缀 |

**最长路径实测**：

```
C:\Users\Jim\Documents\录音\objects\sha256\20\204eaa4edb4c3dcc...64字符.mp3
≈ 30 + 8 + 7 + 2 + 64 + 4 = 115 字符
```

远低于 260，安全。但如果用户把 Library 放在深层目录（`D:\学校\2026春季\课程\...\录音`），仍可能逼近上限。**发布前检查最终路径长度，超过 240 就报错而不是静默失败**。

## 4. 垃圾回收

任务书明确："第一阶段不要直接启用无条件自动删除"。所以 GC 是一个**三阶段流程**，默认全禁用。

### 4.1 引用保护

对象被以下任一引用时不可回收：

```sql
SELECT DISTINCT object_sha FROM assets WHERE current_sha IS NOT NULL
UNION SELECT object_sha FROM asset_versions
UNION SELECT object_sha FROM artifacts
UNION SELECT object_sha FROM backup_objects
UNION SELECT target FROM storage_operations WHERE state = 'pending'
```

**[决策]** 备份引用也算保护。因为备份的价值在于"能恢复"，如果备份引用的对象在原库被删了而备份目录没有副本，备份就是残的。

这与"备份包含全部正式素材"（决策 2）一致。

### 4.2 三阶段

```
Stage 1  Dry Run（默认）
         列出候选：hash、大小、最后引用时间、当前引用数
         不删除任何东西，输出报告

Stage 2  Candidate（用户勾选）
         用户明确选择要删的对象
         再次校验零引用（防止 Dry Run 之后新增引用）

Stage 3  Execute（需二次确认）
         删除文件 → 更新 storage_operations
         写入清理日志（谁、何时、删了什么、释放多少）
```

### 4.3 清理日志

不复用 `app_settings`，也不新建表——写进 `storage_operations`：

```
kind    = 'gc'
state   = 'committed'
detail  = {"objects": [{"sha": "...", "bytes": 89100000, "reason": "zero refs"}], "freed": 89100000}
```

好处：与文件操作使用同一张表，时间线统一，`storage_operations` 的保留规则自动适用。

## 5. 外部引用素材

**[事实]** `source.rs:67-80` 支持 `Sources::Reference`：只记 `{path, size, sha256, storage: "external"}`，文件不在库内。

这类素材的**断链风险是真实的**：用户移动/删除原文件，我们就读不到。

2.1 的三个处理：

1. **打开课堂时校验**（`verify_external_source` 已有，`source.rs:161`）：路径存在 + 大小一致 + hash 一致。
2. **缺失时降级提示**：不从资产列表移除，标 `missing`，UI 上说明"原文件不在了，请重新关联"。
3. **提供"纳入库内"动作**：用户点一下，把 external 转成 owned（复制或硬链接进 objects）。

**[建议]** 默认导入走 `Link`（硬链接），仅在跨卷时回退复制。理由见 §6。

## 6. 硬链接：解决"剪辑软件丢媒体"的根本手段

剪辑软件丢媒体的根因是**记路径**。路径指向的文件被移动或删除，链接就断了。

硬链接记的是 **inode**：

```
原文件  C:\录音\录音 (3).mp3  ─┐
                                ├─► 同一个 inode
库内    objects/sha256/5e/…    ─┘
```

- 用户删原文件 → 库内那份仍在（引用计数 2 → 1）
- 用户移动原文件 → 库内那份不受影响
- **额外占用：0 字节**

### 6.1 实现

```rust
pub enum Sources {
    Copy(Vec<PathBuf>),
    Reference(Vec<PathBuf>),
    Link(Vec<PathBuf>),      // 新增
}
```

```rust
match fs::hard_link(&source, &dest) {
    Ok(()) => storage = "linked",
    // ERROR_NOT_SAME_DEVICE = 17
    Err(e) if e.raw_os_error() == Some(17) => {
        copy_and_hash(&source, &dest)?;
        storage = "copied";
    }
    Err(e) => return Err(e),
}
```

### 6.2 唯一的代价

**[事实]** 硬链接意味着**改原文件会改库内副本**——它们是同一份数据。

这是真实风险，必须在 UI 上处理：

- 导入后记录 `sha256`
- 每次打开课堂做轻量校验（大小 + 首尾各 1 MB 的 hash）
- 检测到变化 → 创建新 `asset_version`（reason = `replace`），**保留旧对象**，并在 UI 上提示"原文件已被修改"

**不要**尝试"阻止用户修改原文件"——那是做不到的。能做的是**发现并保留历史**。

### 6.3 跨卷回退

用户的库和录音都在 `C:\` 上时全部走硬链接（零成本）。库在外置盘时自动退回复制，行为与小节 3 相同，只是不省空间。

**这不是缺陷，是降级**。文档要写清：硬链接是优化，不是正确性依赖。

## 7. Artifact

### 7.1 与 Asset 的区别

| | Asset | Artifact |
|---|---|---|
| 来源 | 用户导入 | AI 生成 |
| 可编辑 | 否（换版本） | 否（重新生成新版本） |
| 是否进备份 | 是 | 是 |
| 是否可删除 | 用户确认后 | 随课堂删除 |
| 命名 | 用户给的 `display_name` | 内容 hash |

### 7.2 现有实现（沿用）

**[事实]** `artifact.rs:12` 的 `publish_artifact(root, value) -> Result<String>`：

- 把 JSON 序列化后算 hash
- 存到内容寻址路径
- 返回 hash 作为 artifact id

这正是 2.1 要的模式。2.1 只加一件事：**在 `artifacts` 表登记**，让它能被 GC 保护逻辑看到。

现状是 artifact 只存在于文件系统 + lesson JSON 的引用里，没有独立的库表记录——这会让 GC 无法判断某个 artifact 文件是否还有人引用。

## 8. 目录布局

```
<library_root>/
├── database/
│   └── classroom.db          # 仅当该 Library 拥有数据库（见 Q1）
├── objects/
│   └── sha256/
│       ├── 20/204eaa4e….mp3
│       └── e1/e1d57268….mp3
├── artifacts/
│   └── <hash>.json
├── derived/                   # 可再生产物，不进备份
│   ├── waveforms/
│   └── pages/
├── cache/                     # 可删
│   └── stages/
├── staging/                   # 写入中，启动时清理
├── logs/
└── backups/                   # 若备份写在库旁（可配置到外部）
```

**对比现状**（**[事实]** 实测目录）：

```
assets/        514 MB（按 lesson 分目录，重复 175 MB）
backups/
cache/
database/
derived/
logs/
models/        14.5 GB（2.1 移出）
```

变化：`assets/` → `objects/sha256/`，`models/` 移出，新增 `staging/`。

## 9. 验证计划

| 项 | 方法 | 通过标准 |
|---|---|---|
| 内容去重 | 同一文件导入两次 | `objects` 只有一行，`assets` 两行指向同一 hash |
| 硬链接 | 导入后删原文件 | 库内对象仍可读 |
| 同分区零成本 | 导入 100 MB 文件 | 磁盘占用增长 < 1 MB |
| 跨卷回退 | 库在 D:，源在 C: | 自动复制，`storage = "copied"` |
| 崩溃恢复 | 写 staging 时 kill -9 | 重启后 `.partial` 被清理，op 标 `aborted` |
| 孤儿检测 | 手造一个 objects 里的孤儿文件 | 出现在 GC Dry Run 列表 |
| GC 保护 | 对象被备份引用 | 不在候选列表 |
| 路径过长 | Library 放在 200 字符深目录 | 发布前报错，不是静默失败 |

**未验证**（需真实环境）：杀毒软件干扰、外置盘拔插、并发导入同一文件。

## 10. 未决

| # | 问题 | 影响 |
|---|---|---|
| Q5 | Object 按 Library 隔离还是全局共享 | 现设计为**每 Library 独立 `objects/`**；若改全局，`object_locations` 语义变化 |
| Q11 | 对象路径是否带扩展名 | 影响用户直接打开文件时的体验，不影响唯一性 |
| Q12 | 硬链接是否设为默认 | 若默认，跨卷用户会看到"没有加速"的困惑 |
