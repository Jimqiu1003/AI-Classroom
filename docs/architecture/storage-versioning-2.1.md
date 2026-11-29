# Versioning & Naming 2.1

- **状态**：已定（随 ADR 一起冻结）
- **上游**：[`ADR-Storage-2.1.md`](./ADR-Storage-2.1.md)
- **基线**：`main@9127e5a`，产品版本 `2.0.0-rc.2`

---

## 1. 现状审计

**[事实]** 当前存在七个版本号，分布在六个位置：

| 位置 | 值 | 格式 |
|---|---|---|
| `apps/desktop/package.json` | `2.0.0-rc.2` | 语义化 |
| `apps/desktop/src-tauri/Cargo.toml` | `2.0.0-rc.2` | 语义化 |
| `apps/desktop/src-tauri/tauri.conf.json` | `2.0.0-rc.2` | 语义化 |
| `crates/storage/Cargo.toml` | `2.0.0-rc.2` | 语义化 |
| `workers/ai/worker.py` `WORKER_VERSION` | `2.0.0rc2` | **缺两点** |
| `workers/ai/pyproject.toml` `version` | `2.0.0rc2` | **缺两点** |
| `workers/ai/worker.py` `IPC_VERSION` | `2` | 整数 |
| `crates/storage/src/schema.rs` | `4` | 整数 |
| `worker.py` `ASR_CHECKPOINT_VERSION` / `STUDY_NOTE_VERSION` | `1` / `2` | 整数 |
| Git tag | `V2.0-rc2` | **缺 `.0`，rc 后无点** |

### 1.1 三处不一致

**① `WORKER_VERSION = "2.0.0rc2"`**

`workers/ai/worker.py:610`：

```python
WORKER_VERSION = "2.0.0rc2"
```

缺 `.` 和 `-`。如果任何地方拿它做字符串比较或 SemVer 解析，都会失败。

**[事实]** 这个值会被写进 `runs` 里的 `worker_version` 字段（实测数据里能看到 `"1.0.0-rc.2"` 与 `"1.0.0"` 两种历史值）。也就是说**历史数据里已经混着两种格式**。

**② Git tag 格式**

```
V2.0-rc2      ← 实际
2.0.0-rc.2    ← package.json
```

`V2.0-rc2` 缺 patch 位，`rc2` 缺分隔点。它与人能读的版本号对不上，也与 SemVer 对不上。

**③ 缺少两个轴**

- **存储布局版本**：现在 `assets/` 目录结构变了，但没有任何版本标记
- **备份格式版本**：`backup_library` 产出的包没有格式声明

结果：一个 2.0 的备份交给 2.1，程序不知道能不能读。

## 2. 五个版本轴

每个轴管一件事，**不能合并**。

| # | 轴 | 位置 | 语义 | 变化意味着 |
|---|---|---|---|---|
| 1 | **产品版本** | `package.json` / `Cargo.toml` / `tauri.conf.json` | 给用户看的版本 | 有新功能或修复 |
| 2 | **Schema 版本** | `PRAGMA user_version` | 数据库结构 | **旧程序拒绝打开** |
| 3 | **存储布局版本** | `app_settings.layout_version` | 目录与文件组织 | 需要重整文件 |
| 4 | **备份格式版本** | `manifest.json.schema` | 备份包结构 | 旧程序读不了 |
| 5 | **IPC 版本** | `IPC_VERSION`（两侧） | Rust↔Python 协议 | worker 与桌面不兼容 |

### 2.1 为什么必须分开

举一个真实的失败场景：

```
产品版本 2.1.0 发布了
  → 用户没升级，还在 2.0.0
  → 2.1 写出的库，2.0 打开
```

如果只有一个版本号，2.0 看到"2.1.0 > 2.0.0"就拒绝——**但它可能完全能读**，因为 2.1 只是加了 UI。

反过来，如果 2.1 偷偷改了目录结构却没变产品版本，2.0 打开会读到半个库。

**Schema 版本回答"这个库我能不能读"，产品版本回答"这是哪一版软件"。两者不是一回事。**

### 2.2 各轴的独立演进

```
产品   2.0.0-rc.2 ──► 2.1.0 ──► 2.1.1 ──► 2.2.0 ──► 3.0.0
Schema         4  ──►   5  ──►   5   ──►   6   ──►   6
布局           —  ──►   1  ──►   1   ──►   1   ──►   2
备份           —  ──► "2.1" ──► "2.1" ──► "2.1" ──► "3.0"
IPC            2  ──►   2  ──►   2   ──►   2   ──►   3
```

注意 `2.1.1`（bugfix）：产品变了，其他轴**全不变**。

## 3. 命名规范

### 3.1 产品版本

```
MAJOR.MINOR.PATCH
MAJOR.MINOR.PATCH-rc.N
```

规则：

| 变化 | 何时 |
|---|---|
| **MAJOR** | 破坏性变更：Schema 不再向后兼容、备份格式不兼容、IPC 协议破坏 |
| **MINOR** | 新功能，向后兼容：新增表、新增界面、新增模型角色 |
| **PATCH** | 只修 bug，无新功能 |
| `-rc.N` | 预发布，从 N=1 递增，**同一 rc 号不重复发布** |

**具体到 2.1**：

- `2.1.0-rc.1`：PR A–E 完成，内部验证
- `2.1.0-rc.2`：PR F–H 完成，迁移可用
- `2.1.0`：PR J 或 Storage Center 完成后正式发布

### 3.2 Schema 版本

```
PRAGMA user_version = 5
```

- **单调递增整数**，只加不减
- 每个 PR 若改表结构，**必须** +1
- 常量在 `crates/storage/src/schema.rs` 的 `SCHEMA_VERSION`
- 迁移函数按 `version` 分支，每步独立

**不允许**：
- 跳号（4 → 6）
- 复用已用过的号
- 一个 PR 里跨两个版本

### 3.3 存储布局版本

新增，存在 `app_settings`：

```sql
INSERT INTO app_settings(key, value) VALUES ('storage.layout_version', '1');
```

| 版本 | 布局 |
|---|---|
| （无） | 2.0 的 `assets/<kind>/<lesson>/<asset>.<ext>` |
| **1** | 2.1 的 `objects/sha256/<xx>/<hash>` |

变化时：程序检测到 `layout_version < 期望值`，提示"需要重整文件"，走 PR C 的迁移流程。

### 3.4 备份格式版本

`manifest.json`：

```json
{ "schema": "2.1", ... }
```

用 `"MAJOR.MINOR"` 字符串，**不用 patch**：备份格式不会因为修 bug 而变。

| 值 | 结构 |
|---|---|
| （无 manifest） | 2.0 的裸目录备份 |
| `"2.1"` | 含 counts / models_required / external_refs |

读取规则：

```
manifest.schema 缺失      → 按 2.0 格式处理（有就尽力恢复）
"2.1"                    → 正常读取
"2.2" / "3.0" 等更高     → 拒绝，提示升级
"2.1" 但字段缺失          → 尽力恢复 + 警告
```

### 3.5 IPC 版本

```
IPC_VERSION = 2
```

- 整数，两侧必须相等（`worker.py:612` 与 `ipc.rs` 的 `VERSION`）
- 握手时校验（`worker.py:668` 现有逻辑）
- 加上即破坏性：旧 worker 不能配新桌面

### 3.6 Git tag

```
v2.1.0
v2.1.0-rc.1
```

**规则**：

- 全小写 `v` 前缀
- 与 `package.json` 的 `version` **逐字相同**（去掉 `v`）
- 用 **annotated tag**，消息里带版本摘要

**历史 tag 不重命名**（`V2.0-rc2` 等保留原样）。改历史 tag 会破坏已有引用。

但发布流程要记录这个历史差异：

```
V2.0-rc2   ↔  2.0.0-rc.2     （旧格式）
v2.1.0     ↔  2.1.0          （新格式）
```

### 3.7 产物命名

安装包：

```
AI.Classroom.Companion.2.1.0_x64-setup.exe
AI.Classroom.Companion.2.1.0-rc.1_x64-setup.exe
```

沿用 Tauri 默认模板（`<product>_<version>_<arch>-setup.exe`），不做自定义。

备份包：

```
backup-20261129-143000-2.1.zip      ← 或目录
       └─ 时间戳 ─┘ └格式┘
```

时间戳用 `YYYYMMDD-HHMMSS`（本地时间，与 manifest 里的 ISO 时间互补）。

## 4. 版本对应矩阵

### 4.1 历史

| 产品 | Schema | 布局 | 备份 | IPC |
|---|---|---|---|---|
| 1.0.0-rc.1 | ? | — | — | ? |
| 1.0.0-rc.2 | 1–3 | — | — | 1 |
| 2.0.0-rc.1 | 4 | — | — | 2 |
| **2.0.0-rc.2**（当前） | **4** | **—** | **—** | **2** |

历史 Schema 版本具体对应关系未逐一考证，标 `?`。**不猜测**。

### 4.2 规划

| 产品 | Schema | 布局 | 备份 | IPC | 里程碑 |
|---|---|---|---|---|---|
| 2.1.0-rc.1 | 5 | 1 | `"2.1"` | 2 | PR A–E |
| 2.1.0-rc.2 | 5 | 1 | `"2.1"` | 2 | PR F–H |
| **2.1.0** | **5** | **1** | **`"2.1"`** | **2** | 正式发布 |
| 2.1.x | 5 | 1 | `"2.1"` | 2 | bugfix |
| 2.2.0 | 6 | 1 | `"2.1"` | 2 | 新增功能 |
| 3.0.0 | 6+ | 2 | `"3.0"` | 3 | 破坏性变更 |

## 5. 发布流程（改哪些文件）

每次发版必须同步改动，**一处不改就会出现 2.0.0rc2 那种不一致**。

```powershell
# 1. 五处产品版本（必须完全一致）
apps/desktop/package.json              "version"
apps/desktop/src-tauri/Cargo.toml      [package] version
apps/desktop/src-tauri/tauri.conf.json "version"
crates/storage/Cargo.toml              [package] version
workers/ai/pyproject.toml              [project] version   ← 2026-11-29 审计补入

# 2. worker 版本（格式必须是 2.1.0-rc.1，不是 2.1.0rc1）
workers/ai/worker.py                   WORKER_VERSION
# 注意：worker.py 的 WORKER_VERSION 与 pyproject.toml 的 version 是两个位置、
#       同一个值。测试 `bundled_worker_reports_the_version_its_package_declares`
#       会读 pyproject.toml 并与 worker 上报的版本比对，不一致即失败。

# 3. CHANGELOG 顶部新增一节

# 4. Git tag
git tag -a v2.1.0 -m "2.1.0 storage architecture"
```

**校验脚本**（建议加入 CI）：

```
读五个产品版本 → 必须全部相等
读 WORKER_VERSION → 必须能匹配 ^\d+\.\d+\.\d+(-rc\.\d+)?$
比对 git tag（若在打 tag 的构建） → 必须等于 v + 产品版本
```

**这条校验能在 CI 里拦住格式不一致**，比人工 review 可靠。

## 6. 兼容性规则

当某个轴变化时，程序与用户分别应该怎么做：

| 轴变化 | 旧程序打开新数据 | 新程序打开旧数据 | 用户看到 |
|---|---|---|---|
| **Schema +1** | **拒绝**（`schema.rs:78`） | 自动迁移 | "请升级应用" |
| 布局 +1 | 读到空目录（危险） | 提示重整 | "需要重新整理文件" |
| 备份 +0.1 | 按旧格式尽力读 | 正常 | 无感 |
| 备份 +1.0 | **拒绝** | — | "备份来自更新版本" |
| IPC +1 | 握手失败 | 握手失败 | "组件版本不匹配" |
| 产品 PATCH | 无影响 | 无影响 | 无感 |

**"布局 +1" 是唯一有静默风险的**——旧程序不会拒绝，只会读不到文件。所以：

- 布局版本必须**写进库**（`app_settings`）
- 旧程序启动时如果读到不认识的 `layout_version`，应该**警告而不是继续**

但旧程序（2.0）不知道这个 key 的存在，做不到警告。

**缓解**：布局变化（PR C）必须**同时**升 Schema 版本。这样旧程序会因 Schema 拒绝打开，而不是静默读空。

**这是本次规划新增的一条硬规则**：

> 布局版本变化时，Schema 版本必须同时递增。

## 7. 内容版本（worker 内部）

worker 里还有两种内容版本，与上面五个轴无关，但需要记录：

| 常量 | 值 | 作用 |
|---|---|---|
| `ASR_CHECKPOINT_VERSION` | 1 | 断点续做的结构版本 |
| `STUDY_NOTE_VERSION` | 2 | 笔记结构版本（已写进 `summary.schema_version`） |

**规则**：内容结构变化时 +1，与产品版本解耦。

**现状问题**：`STUDY_NOTE_VERSION = 2` 会写进笔记数据（实测 `summary[].schema_version = 2`）。如果将来改成 3，**旧笔记仍需按 2 解释**——所以读取时要按字段判断，不能假设当前版本。

## 8. 需要修正的三处

| # | 问题 | 修正 | 时机 |
|---|---|---|---|
| 1 | `WORKER_VERSION = "2.0.0rc2"` | 改成 `"2.0.0-rc.2"` | PR A（顺手） |
| 2 | 历史 `worker_version` 数据混格式 | 读取时归一化比较，不按字符串相等 | PR H（切换时） |
| 3 | Git tag 格式 | 新 tag 用 `v2.1.0`，历史不重命名 | 下次发版 |

**第 2 条要注意**：实测数据里有 `"1.0.0-rc.2"` 和 `"1.0.0"` 两种历史值。做"结果是否可复用"判断时，**不能直接字符串比较**，需要归一化。

## 9. 命名约定汇总

| 对象 | 格式 | 例子 |
|---|---|---|
| 产品版本 | `MAJOR.MINOR.PATCH[-rc.N]` | `2.1.0-rc.1` |
| Git tag | `v` + 产品版本 | `v2.1.0` |
| Schema | 整数 | `5` |
| 布局 | 整数 | `1` |
| 备份格式 | `"MAJOR.MINOR"` | `"2.1"` |
| IPC | 整数 | `2` |
| 内容 | 整数 | `2` |
| 安装包 | `<product>_<version>_<arch>-setup.exe` | `AI.Classroom.Companion.2.1.0_x64-setup.exe` |
| 备份包 | `backup-YYYYMMDD-HHMMSS-<backupFormat>` | `backup-20261129-143000-2.1` |
| 迁移快照 | `schema-<fromVersion>-<uuid>` | `schema-4-a1b2…` |
| 数据库表 | `snake_case` 复数 | `transcript_segments` |
| 数据库列 | `snake_case` | `start_ms` |
| 存储路径 | `kebab-case` 目录 | `objects/sha256/` |

## 10. 未决

| # | 问题 | 建议 |
|---|---|---|
| Q24 | 是否在 CI 加版本一致性校验 | 建议加，能拦住格式漂移 |
| Q25 | 历史 tag `V2.0-rc2` 是否补一个 `v2.0.0-rc.2` 别名 tag | 建议不补，避免两个 tag 指向同一 commit 造成混淆 |
