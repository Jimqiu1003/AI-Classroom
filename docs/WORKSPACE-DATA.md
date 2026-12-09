# 工作区外部数据与恢复说明

本文件记录 `D:\01_MyProjects\AI Classroom` 下**不在 Git 里**的目录构成，目的是在清理工作区或更换机器后，能判断哪些内容必须找回、哪些可以重建。

统计时间：2026-12-09。数据会变化，体积以当时实测为准。

## 目录布局

```
D:\01_MyProjects\AI Classroom\
├── AI Classroom-workspace\   ← Git 仓库（源码、测试、CI）
├── AI Classroom Data\        ← 运行时数据，无版本控制
└── AI Classroom Lab\         ← 构建产物与历史备份，无版本控制
```

## AI Classroom Data（约 14.9 GB）

### 可重新下载的模型（约 9.2 GB）

这些是 Hugging Face 上的公开模型，目录内保留了 `config.json`、`.gitattributes`、`README.md`，可按原名重新拉取。**不需要备份文件本体**，只需保留下表。

| 目录 | 体积 | 预期来源（重建前核对 `config.json`） |
|---|---:|---|
| `faster-whisper-large-v3` | 2,948 MB | `Systran/faster-whisper-large-v3`（CTranslate2 格式，含 `model.bin`） |
| `Qwen3-ASR-1.7B` | 4,485 MB | `Qwen/Qwen3-ASR-1.7B`（safetensors 两分片） |
| `Qwen3-ForcedAligner-0.6B` | 1,755 MB | `Qwen/Qwen3-ForcedAligner-0.6B` |
| `speaker-diarization-community-1` | 31 MB | `pyannote/speaker-diarization-community-1` |

### 可重建的运行环境（约 5.6 GB）

`models/worker-env/` 是一个 Python 虚拟环境（`Lib/`、`Scripts/`、`pyvenv.cfg`），44,038 个文件。

重建方式：用 `workers/pyproject.toml` 在 Python 3.12 下创建 venv 并安装依赖。**不需要备份**。

### 唯一数据（约 19 MB，必须找回）

| 路径 | 体积 | 说明 |
|---|---:|---|
| `database/classroom.db` | 4 KB | SQLite 主库 |
| `database/classroom.db-wal` | 1.0 MB | 未合并的 WAL，**含最近写入，不能只拷主库** |
| `database/classroom.db-shm` | 32 KB | 共享内存索引，可重建 |
| `assets/*.m4a` | 18 MB | 导入的音频素材（2 个文件） |

**`Data/` 下唯一无法从别处再生的数据。** 清理前必须单独打包。

`Lab/Backup Drill/backup-20261127/` 里还有一批更早的真实录音与数据库（431 MB），性质相同，不要当成"测试产物"删掉。

按 `AGENTS.md` §2，真实录音、用户数据库与导出结果**不得提交到 Git**。这部分只能在本机或加密外部介质另行备份，不要指望从 GitHub 恢复。

拷贝 SQLite 时的正确做法：先关闭占用该库的进程，或使用 `sqlite3 classroom.db ".backup"`；直接复制 `classroom.db` 而漏掉 `-wal` 会丢失最近写入。

## AI Classroom Lab（约 1.3 GB）

按可丢弃程度分类：

| 目录 | 体积 | 性质 | 处理建议 |
|---|---:|---|---|
| `Backup Drill/backup-20261127/` | 431 MB | **12 个真实课堂录音、数据库与派生笔记** | **必须保留**，唯一完整的历史课次 |
| `Backup Drill/restore-20261127/` | 431 MB | 上一项的恢复验证副本，音频文件名集合完全相同 | 保留一份即可 |
| `Backup Drill/2.3.0-before-2.4.0-rc.1-*/` | 51 MB | 升级前程序快照（exe + PyInstaller runtime） | 可重建 |
| `Stabilization Backup/2026-11-28-v4/classroom-v3.db*` | 1.4 MB | 真实数据库快照，**可能含当前库已删的课次** | 确认后再删 |
| `Stabilization Backup/` 其余 | 145 MB | exe 副本与 py 快照 | 可重建 |
| `RC2 Audio Test 2026-11-24-1551xx/` | 141 MB | 三次 E2E 运行产物（含 `models/` 副本） | 可丢 |
| `AI Classroom Companion/` | 51 MB | 已构建的 exe 与 `cloud_api.py` 快照 | 可重建 |
| `AI Classroom Companion-rollback-2.6.6/` | 51 MB | 2.6.6 回滚点 | 版本已过则丢 |
| `V1.0-rc2/` | 14 MB | 1.0.0-rc.2 安装包与 `SHA256SUMS.txt` | 发布物，建议保留校验文件 |
| `RC2 Worker Backup/` | 11 MB | 三个 worker/cloud_api 的旧版本快照 | 对应提交若已在 Git 历史中则可丢 |
| `P0-UI-Audit-cceaa90/` 等三个 | 约 1 MB | 审查期文档 | 可并入仓库后丢弃 |

`Lab/` 里的 `.py` 文件是历史快照。当前源码在 `workers/`（`cloud_api.py`、`worker.py`），且仓库已跟踪 9 个 `.py` 文件。把 Lab 里的旧版与对应提交比对后再决定去留。

## 删除本地前的检查清单

- [ ] `AI Classroom Data/database/` 与 `assets/` 已单独打包（19 MB）
- [ ] `Lab/Backup Drill/backup-20261127/` 已单独打包（431 MB）
- [ ] 两个包已复制到工作区之外的介质，并留下 SHA-256 校验值
- [ ] 所有本地分支已推送：`git for-each-ref --format='%(refname:short) %(upstream:short)' refs/heads` 无空 upstream
- [ ] 工作树干净：`git status --short` 无输出
- [ ] 模型目录按上表可重新拉取，venv 可重建

## 恢复步骤

1. `git clone https://github.com/Jimqiu1003/AI-Classroom.git`，切到需要的分支
2. 按上表拉取模型到 `models/` 对应目录
3. 用 `workers/pyproject.toml` 重建 `worker-env`
4. 解包 `database/` 与 `assets/` 回 `Data/` 下
5. 启动桌面端验证能读到历史课次与音频
