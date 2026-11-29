# Storage Directory Contract 2.1

- **状态**：已定稿（Q1 = AppData 固定，Q5 = 每库独立）
- **上游**：[`storage-architecture-2.1.md`](./storage-architecture-2.1.md)
- **基线**：`main@9127e5a`，实测 Windows 11 / NTFS

---

## 1. 十三条路径总表

任务书要求的十三类路径，逐项给五项属性。

| # | 路径类别 | 默认位置 | 可自定义 | 进备份 | 可删 | 可跨库共享 |
|---|---|---|---|---|---|---|
| 1 | 应用程序安装目录 | `%LOCALAPPDATA%\Programs\AI Classroom Companion` | 是（安装时） | 否 | 否（卸载） | — |
| 2 | Global App Data | `%LOCALAPPDATA%\AI Classroom` | 否 | 部分 | 否 | 是 |
| 3 | Global Database | `<AppData>\classroom.db` | **Q1** | **是** | 否 | 是 |
| 4 | Library Data Root | 用户选择（默认 `%USERPROFILE%\Documents\录音`） | **是** | 是（整体） | 否 | 否 |
| 5 | Object Store | `<Library>\objects\` | 否（随 Library） | **是** | 零引用+确认 | 否 |
| 6 | Artifact Store | `<Library>\artifacts\` | 否 | **是** | 随课堂 | 否 |
| 7 | Global Model Store | `<app_local_data_dir>\models\` | **是** | 否 | 无租约 | **是** |
| 8 | Runtime Store | `<AppData>\models\runtimes\` | 随模型根 | 否 | 未使用 | **是** |
| 9 | Cache Store | `<Library>\cache\` | 否 | 否 | **随时** | 否 |
| 10 | Staging | `<Library>\staging\` | 否 | 否 | 启动时 | 否 |
| 11 | Backup Vault | 用户选择（默认 `<Library>\backups\`） | **是** | — | 按策略 | 否 |
| 12 | Export | 用户每次选择 | **是** | 否 | 随时 | — |
| 13 | Logs | `<Library>\logs\` + `<AppData>\logs\` | 否 | 否 | 按大小 | 否 |

**读法**：第 5 列"可删"凡带条件的，都必须 Dry Run + 用户确认（见 `object-artifact-store-2.1.md` §4）。

## 2. 完整目录树

```
<app_local_data_dir>\                                ← ② Global App Data（Tauri 决定）
├── classroom.db                                  ← ③ 唯一权威库（Q1 待定）
├── classroom.db-wal                              ← 运行时存在
├── classroom.db-shm
├── models\                                       ← ⑦ Global Model Store
│   ├── .classroom-model.json
│   ├── .active
│   ├── .versions\<id>\<revision>\...
│   ├── .downloads\*.partial
│   └── runtimes\                                 ← ⑧ Runtime Store
│       ├── python-3.12\
│       └── ffmpeg-7.1\
├── logs\                                         ← ⑬ 全局日志
└── prefs.json                                    ← 界面偏好（不进备份）

%LOCALAPPDATA%\Programs\AI Classroom Companion\   ← ① 安装目录
├── classroom-companion.exe
├── worker\worker.py
└── runtime\python.exe

<Library Root>                                    ← ④ 用户选的库根
├── objects\sha256\<xx>\<hash>                    ← ⑤ Object Store
├── artifacts\<hash>.json                         ← ⑥ Artifact Store
├── derived\                                      ← 可再生产物
│   ├── waveforms\
│   └── pages\
├── cache\stages\                                 ← ⑨ 可删
├── staging\                                      ← ⑩ 写入中
├── logs\                                         ← ⑬ 库级日志
└── backups\                                      ← ⑪ 默认备份位置（可改到外部）
```

**对比现状**（**[事实]** 实测）：

```
现有                       2.1
assets/                    → objects/sha256/
backups/                   → backups/（保留）
cache/                     → cache/（保留）
database/                  → 数据库移到 AppData（Q1）
derived/                   → derived/（保留）
logs/                      → logs/（保留）
models/  14.5 GB           → 移出到 AppData
录音*.mp3（散在库根）      → 导入后进 objects/ 或硬链接
```

## 3. 逐项说明

### ① 应用程序安装目录

- **内容**：exe、`worker.py`、内置 Python 运行时
- **不进备份**：可以从安装包重装
- **升级时**：安装程序替换，**不碰**任何用户数据
- **约束**：不得在此目录写入用户数据或配置（Program Files 无写权限）

### ② Global App Data

- **内容**：数据库、模型、全局日志、界面偏好
- **可删吗**：不能。删掉等于丢失所有课堂索引
- **不进库备份的部分**：`prefs.json`（界面偏好，重建成本极低）

### 关于 `<app_local_data_dir>`

Tauri 的 `app_local_data_dir()` 由 `tauri.conf.json` 的 `identifier` 决定，**不是产品名**。

本项目 `identifier` 是 `local.jim.aiclassroom`，因此实际路径为：

```
C:\Users\<用户>\AppData\Local\local.jim.aiclassroom\
```

文档早期写的是 `%LOCALAPPDATA%\AI Classroom\`，与实现不符，已更正为符号形式。
若要改成产品名目录，需要同时改 `identifier` 并接受一次路径迁移（现有用户的数据要搬）。

### ③ Global Database

任务书决策 1 要求全局单一。位置有两种选择（**Q1 未决**）：

| 方案 | 位置 | 优点 | 缺点 |
|---|---|---|---|
| **A（建议）** | `%LOCALAPPDATA%\AI Classroom\classroom.db` | 与 Library 解耦，换库不换库 | 用户无法"把整个项目拷到 U 盘" |
| B | 随某个 Library | 可整体迁移 | 多 Library 时语义混乱 |

**建议 A**。理由：数据库是**所有** Library 的登记表，物理上跟随某一个 Library 会让"哪个是主库"变成隐式知识。

**备份必须包含它**，用 `create_database_snapshot`，不能直接复制 `.db` 文件（WAL 中的数据不在主文件里）。

### ④ Library Data Root

- **用户可选**：可以是任意目录，包括外置盘
- **整体可迁移**：整个目录拷到新位置后，应用需"重新定位"（§5）
- **约束**：
  - 不能是 AppData 的子目录（会与全局数据混淆）
  - 不能是安装目录的子目录（卸载会删数据）
  - 不能是另一个 Library 的子目录（嵌套会导致对象归属不清）

### ⑤ Object Store

```
<Library>\objects\sha256\<前2位>\<64位hash>[.ext]
```

详见 [`object-artifact-store-2.1.md`](./object-artifact-store-2.1.md)。

**关键**：`objects/` 目录是**唯一**的正式对象位置。不允许在 Library 内其他地方存放正式素材。

### ⑥ Artifact Store

```
<Library>\artifacts\<hash>.json
```

现有实现已经在用这个路径（`artifact.rs`）。2.1 只加数据库登记。

### ⑦ Global Model Store

详见 [`global-model-store-2.1.md`](./global-model-store-2.1.md)。

**可自定义**：设置里能改根目录。改的时候要检查：
1. 新目录不是任何 Library 的子目录
2. 新目录不在安装目录内
3. 有足够空间

### ⑧ Runtime Store

```
<AppData>\models\runtimes\python-3.12\
<AppData>\models\runtimes\ffmpeg-7.1\
```

**为什么放在模型根下而不是 AppData 顶层**：让"存储占用"页面能一次统计全部运行时开销；也让"自定义模型根"顺带迁移运行时（否则用户换了盘，Python 还在旧盘）。

**[未决 Q14]** 是否随模型根一起移动。

### ⑨ Cache Store

```
<Library>\cache\stages\<cache_key>.json
```

现有实现（`cache.rs`）已经在这个位置。**随时可删**，删了只会让下次重跑变慢。

### ⑩ Staging

```
<Library>\staging\<operation_id>.partial
```

**启动时扫描**：任何遗留文件，按 `storage_operations` 的 `pending` 记录判断续做还是删除。

### ⑪ Backup Vault

- **默认**：`<Library>\backups\`
- **强烈建议改到外部**：备份与被备份数据在同一块盘上时，盘坏了两个一起丢
- **UI 应该提示这一点**，但不要强制

### ⑫ Export

用户导出笔记/转录时的目标目录。每次弹选择框，不记忆默认位置（记忆会带来"上次导出到哪了"的困惑）。

### ⑬ Logs

- 库级日志：`<Library>\logs\`（课堂处理记录）
- 全局日志：`<AppData>\logs\`（应用启动、迁移、模型）

**按大小轮转**，不是按天。单文件上限建议 10 MB，保留 5 个。

## 4. 多 Library

```
                  ┌─────────────────────────┐
                  │  classroom.db (全局)     │
                  │  libraries 表：          │
                  │    lib-A → C:\录音       │
                  │    lib-B → E:\备份\课堂  │
                  └─────────────────────────┘
                            │
        ┌───────────────────┴───────────────────┐
        ▼                                       ▼
   C:\录音\                               E:\备份\课堂\
   ├── objects\                           ├── objects\
   ├── artifacts\                         ├── artifacts\
   └── cache\                             └── cache\
```

规则：

1. **同一时刻只有一个 Library 是"当前打开"的**（简化实现；多 Library 并行处理是性能优化，不是需求）
2. 每个 Library 的 `objects/` 完全独立，**跨库不共享对象**
3. 课堂通过 `library_id` 隔离，跨库查询需要显式 JOIN

## 5. Library 移动与重新定位

### 5.1 用户手动移动目录

```
检测：打开 Library 时 root_path 不存在
  ↓
state = 'moved'
  ↓
UI 提示："找不到课堂库，它被移动了吗？"
  ↓
用户选择新位置
  ↓
校验：新目录下是否有 objects/ 和 database/（若是旧版）
      volume_id 是否匹配（可识别同一块盘换了盘符）
  ↓
更新 libraries.root_path
  ↓
逐对象校验（抽样，不全量）
  ↓
state = 'online'
```

### 5.2 盘符变化（D: → E:）

`volume_id` 的作用就在这里。用 `GetVolumeInformationW` 拿卷序列号，与登记的比对：

- 卷序列号相同 → 是同一块盘换了盘符 → 自动修正路径
- 不同 → 另一块盘 → 提示用户

**这解决了"插上外置盘后盘符变了"的常见问题**。

### 5.3 offline 状态

外置盘未插上时：

- `libraries.state = 'offline'`
- 课堂列表仍可显示（元数据在数据库里）
- 点击课堂 → 提示"请插入包含课堂库的磁盘"
- **不自动删除任何记录**

## 6. 磁盘空间不足

### 6.1 预检

| 操作 | 需要空间 | 检查时机 |
|---|---|---|
| 导入文件 | 文件大小 × 1.05 | 写入前 |
| 备份 | 库大小 × 1.1 | 开始前 |
| 模型下载 | 剩余文件大小 × 1.05 | 每个文件前 |
| 迁移 | 库大小 × 1.5 | Phase 1 |

### 6.2 空间不足时的行为

- **报错而不是静默失败**，且必须说清楚：需要多少、可用多少
- **不删除任何已有数据**来自救
- 部分写入的 staging 文件清理掉

## 7. 路径处理规范

任务书要求"所有路径必须使用 Windows 正确的路径处理方式，不允许硬编码用户绝对路径"。

| 规则 | 做法 | 反例 |
|---|---|---|
| 不硬编码用户名 | `%LOCALAPPDATA%` / `%USERPROFILE%` 环境变量 | `C:\Users\Jim\...` |
| 不硬编码盘符 | 用 `app_data_dir()` 等 API | `D:\AI Classroom\...` |
| 用 `PathBuf` 拼接 | `root.join("objects")` | `format!("{root}\\objects")` |
| 相对路径入库存 | 数据库存 `objects/sha256/xx/hash` | 存绝对路径 |
| 长路径 | 声明 `longPathAware` + 超 240 字符报错 | 静默失败 |
| 大小写 | NTFS 不区分但保留大小写，比较时用 `eq_ignore_ascii_case` | 直接 `==` |
| Unicode | 全链路 UTF-8；避免 `to_string_lossy` 后的往返 | 用 lossy 结果再拼路径 |

**[事实]** 现有代码已经基本遵守：`source.rs:59` 用 `to_string_lossy()`（只用于显示名，可接受），路径拼接用 `join()`。

**一个现存问题**：数据库里存的是**绝对路径**（lesson JSON 的 `assets[].path` 是 `C:\Users\Jim\...`）。这在 Library 移动后会全部失效。2.1 的 `object_locations.relative_path` 就是为了修这个。

## 8. 迁移现有目录

**[事实]** 现有目录与 2.1 的差异：

| 现有 | 2.1 | 动作 |
|---|---|---|
| `assets/audio/<lesson>/<asset>.mp3` | `objects/sha256/xx/hash` | 移动 + 去重 |
| `database/classroom.db` | `<AppData>\classroom.db` | 复制快照后切换 |
| `models/` | `<AppData>\models\` | 移动（Q3） |
| 库根的 `录音*.mp3` | 导入后进 `objects/` | 用户在升级时选择是否纳入 |

**最后一条要小心**：库根那 6 个文件（86.2 MB）是用户自己放的原始录音，其中 1 个已经导入过。迁移时**不要自动删除**，只在 UI 上提示"这 6 个文件在库根，是否需要纳入课堂库？"

## 9. 验证计划

| 项 | 方法 | 通过标准 |
|---|---|---|
| 路径不含用户名 | 全量搜代码 `C:\Users\` | 0 命中（测试除外） |
| 相对路径入库 | 查 `object_locations.relative_path` | 全部非绝对路径 |
| Library 移动 | 移动目录后打开 | 提示重新定位，定位后可用 |
| 盘符变化 | 改盘符后打开 | `volume_id` 识别成功，自动修正 |
| 外置盘拔走 | 拔盘后打开 | `offline`，不报致命错误 |
| 空间不足 | 造一个小于文件大小的盘 | 报错并说明差额 |
| 长路径 | Library 放 200 字符深目录 | 发布前报错 |

## 10. 未决

| # | 问题 | 影响 |
|---|---|---|
| Q1 | 数据库位置（AppData 固定 vs 随 Library） | 第 ③ 项与 §4 |
| Q5 | Object 跨库共享 | §4 规则 2 |
| Q14 | `runtimes/` 是否随模型根移动 | 第 ⑧ 项 |
| Q17 | 库根多余文件是否自动识别为待导入 | §8 最后一段 |
