# 发布门禁清单

适用范围：AI Classroom Companion 2.0 预发行与正式发布。

这份清单回答一个问题：**这个版本能不能给用户**。每一道门都要求可核验的证据，不接受"测试通过了"这种说法。

状态标记：

- `PASS` — 已执行并有证据，证据位置写在括号里
- `FAIL` — 已执行且不通过
- `NOT RUN` — 尚未执行
- `BLOCKED` — 依赖外部条件（真实课堂数据、干净 VM、签名密钥）

任何一道门处于 `FAIL`、`BLOCKED` 或 `NOT RUN`，版本都不能标记为正式发布。

---

## G0 真实 AI 质量

需要 3 节经过授权的真实课堂录音（60–90 分钟、多人发言、含专业术语与公式），配人工校对的 Ground Truth。

| 检查项 | 指标 | 阈值 | 状态 |
|---|---|---|---|
| 转录准确率 | WER | 待确认 | NOT RUN |
| 说话人分离 | DER | 待确认 | NOT RUN |
| 专业术语保真 | Terminology Accuracy | 待确认 | NOT RUN |
| 数字与否定词保真 | Number/Negation Recall | 待确认 | NOT RUN |
| 时间戳精度 | Timestamp Error | 待确认 | NOT RUN |
| 笔记证据覆盖 | Evidence Coverage | 待确认 | NOT RUN |
| 处理速度 | RTF | 待确认 | NOT RUN |
| 内存峰值 | Peak RAM | 待确认 | NOT RUN |
| 显存峰值 | Peak VRAM | 待确认 | NOT RUN |

阈值必须由真实测量确定，不能预先编造。未测之前，这份软件"能不能用"没有答案。

BLOCKED：需要真实课堂素材与人工标注。

---

## G1 数据安全

| 检查项 | 状态 | 证据 |
|---|---|---|
| 备份 → 恢复到新目录 → 数据一致 | PASS | 真实库演练：430.7 MB，备份 6.21 s，恢复 5.77 s，4 节课 / 1 已删除 / 2 课程 / 260 条笔记 / 12 素材 / 7 派生文件，两侧 `integrity_check` 均 ok |
| 导入中断后可恢复且不重复 | PASS | `tests/source_store.rs` 4 项故障注入：批次中途失败、追加失败、来源被拒、重复恢复不误伤已认领素材 |
| Schema 迁移失败回滚 | PASS | `schema_migration` 4 项，含 `failed_backfill_rolls_back_schema_and_leaves_recovery_copy` |
| SQLite WAL 一致性 | PASS | 备份演练覆盖（journal wal→delete） |
| 磁盘空间不足 | NOT RUN | — |
| 备份被中断 | NOT RUN | — |
| 备份被篡改后拒绝恢复 | NOT RUN | — |
| RC1/RC2 历史数据迁移 | NOT RUN | 库里 4 节课均为 1.0 形态，但未做迁移演练 |
| 删除课堂后可恢复 | PASS | `removed_lessons` 软删除 + 恢复流程有测试 |
| 人工修订不被重跑覆盖 | PASS | `keep_reviewed_notes` 现在把修订迁移到新行而非重复追加，2 项测试 |
| 重复迁移不产生重复素材 | PASS | 同上故障注入覆盖 |

---

## G2 任务可靠性

| 检查项 | 状态 | 证据 |
|---|---|---|
| 已完成阶段恢复后不重复执行 | PASS | `workflow_run` 6 项 + 指纹决策 10 项 |
| 已有结果不因恢复而重算 | PASS | 指纹实现：legacy 数据走原路径，代码路径已核对 |
| Chunk 完成部分可继续利用 | PASS | Qwen ASR chunk 检查点有测试（`test_qwen_reuses_verified_chunk_after_worker_interruption`） |
| Worker 强制终止后恢复 | NOT RUN | — |
| GPU OOM 后保存进度 | NOT RUN | — |
| 网络中断 | NOT RUN | — |
| 云端结果未知不自动重发 | NOT RUN | 设计进行中，见 `docs/architecture/durable-attempts.md` |
| 重复请求不重复提交成果 | NOT RUN | — |
| 迟到的旧 Attempt 不覆盖新结果 | NOT RUN | — |
| 低优先级任务不永久饥饿 | PASS | `queue.rs` 等待老化有测试 |

---

## G3 桌面体验与隐私

| 检查项 | 状态 | 证据 |
|---|---|---|
| 未授权资料不发送云端 | PASS | `check_cloud_route` 强制 provider + model，4 项测试 |
| Provider 配置错误时不自动切服务 | PASS | 同上，`cloud=true` 且 `route=None` 现在直接拒绝 |
| 重启后不绕过云端授权 | NOT RUN | — |
| 日志不泄露 API Key | PASS | `scripts/audit/scan-secrets.ps1` 扫真实库：日志 8 个文件全干净；前端产物 3 个文件全干净 |
| 日志不泄露敏感课堂内容 | PARTIAL | 检出 26 处绝对路径（19 处活跃 + 7 处删除残留），非凭据泄露，属可移植性缺陷 |
| 本地模式不依赖云端 | PASS | `test_local_tutor_never_enters_cloud_branch` |
| 失败时能向用户解释 | NOT RUN | — |
| 桌面 E2E 覆盖主要流程 | PASS | `tests/e2e/desktop.mjs` 18 个场景，CI 通过（17m23s） |
| 界面回归有门禁 | PASS | E2E 已进 `windows.yml` |

---

## G4 发布与回滚

| 检查项 | 状态 | 证据 |
|---|---|---|
| Windows 11 x64 全新安装 | NOT RUN | — |
| 旧版原位升级 | NOT RUN | 脚本就绪：`scripts/release/verify-upgrade.ps1`（22 个检查槽位，`-DryRun` 已验证） |
| RC1/RC2 数据兼容 | NOT RUN | — |
| 更新中断后可恢复 | NOT RUN | — |
| Candidate 损坏被拒绝 | PASS | `tests/integration/update-slots.ps1` 已进 CI 并通过 |
| 回滚 | NOT RUN | 槽位级回滚有测试；安装包级未验 |
| 升级后新建课堂与修订保留 | NOT RUN | 脚本会检查，未实跑 |
| 安装目录与用户数据目录分离 | PASS | 真实环境核对：应用在 `AI Classroom Lab`，数据在 `Documents\录音` |
| Authenticode 分发签名 | NOT RUN | 无签名身份与密钥 |

BLOCKED：需要干净 VM 与签名密钥。

---

## G5 发布可追溯

| 检查项 | 状态 | 证据 |
|---|---|---|
| Git Commit | PASS | tag `V2.0-rc1` → `58a891f`（后续提交已越过） |
| 版本号一处一致 | PASS | 五个清单统一 2.0.0-rc.1 / 2.0.0rc1 |
| Rust 版本 | PASS | `Cargo.toml` |
| Worker 版本 | PASS | worker 在 hello 帧自报 `worker_version` + `note_schema` |
| 各 stage 的模型身份 | PARTIAL | `model.id` 有；`model.digest` / `revision` 缺失（worker 不回传加载后的权重哈希） |
| Prompt Bundle | PARTIAL | `prompt.digest` 是整 worker.py 的哈希，粗粒度 |
| 依赖锁 | PASS | `Cargo.lock` + `package-lock.json` |
| 测试结果 | PASS | CI 每次运行留档 |
| Build Manifest | NOT RUN | 没有生成构建清单的机制 |
| Model Manifest | NOT RUN | 模型清单有 SHA-256，但未随发布归档 |
| 签名 | NOT RUN | 同 G4 |

---

## 当前总览

| 门 | 通过 | 部分 | 未执行 | 阻塞 |
|---|---|---|---|---|
| G0 真实 AI 质量 | 0 | 0 | 9 | 全部（缺素材） |
| G1 数据安全 | 7 | 0 | 4 | 0 |
| G2 任务可靠性 | 4 | 0 | 6 | 0 |
| G3 隐私与桌面 | 6 | 1 | 2 | 0 |
| G4 发布与回滚 | 2 | 0 | 6 | 2 |
| G5 发布可追溯 | 6 | 2 | 3 | 0 |

**结论**：G1 基本达标，G3 接近，G2 与 G4 是主要缺口，G0 完全没有数据。

在 G0 有真实测量之前，任何关于"质量"的说法都只是工程判断，不是证据。

---

## 维护约定

- 新增检查项时，同时写明"如何证明"，不接受无法验证的条目
- 状态变化必须更新证据列，写清是哪次运行、哪个文件
- `NOT RUN` 不等于"没问题"，它是待办
- 阈值留空的项目，等真实测量后再填，不要先填一个看起来合理的数字
