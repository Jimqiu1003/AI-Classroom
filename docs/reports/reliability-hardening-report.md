# 可靠性加固报告（2.2.x）

> 基线：`main@c638e6853b319b6306a0c99802f125028824a398`（v2.2.0），工作分支 `fix/reliability-2.2.x`。
> 报告时间：2026-12-01。所有"已验证"都附了实际执行过的命令与结果；没有执行的写在 §F。

---

## A. 执行摘要

### 完成情况

P0 的三项全部完成并带测试；P1 完成四项（执行历史、产物索引、中文搜索、备份完整性），两项只完成一部分（模型库、录音），一项未动（模型指纹）。

| 目标 | 状态 |
|---|---|
| 统一云端请求闸门 | ✅ 代码 + 12 条新测试（含双线程竞态） |
| 任务状态持久化与启动恢复 | ✅ 代码 + 6 条新测试 |
| #22 卡住课堂的只读诊断 | ✅ 新命令 `lesson_diagnostics` + 7 条测试 |
| 备份与恢复完整性 | ✅ 清单 v2、先校验后登记、恢复前全项校验 + 6 条测试 |
| 统一执行历史（Stage Attempts） | ✅ 本地与云端阶段都写，云端与账单同事务同 ID |
| Artifact Registry | ✅ 发布后登记 + 启动补齐 |
| 模型库与生命周期 | ⚠️ 共享根与零拷贝已可用；迁移仍无界面入口 |
| 模型指纹 revision/digest | ✅ 模型身份测量 + 指纹接入（第二轮完成） |
| 中文全文搜索 | ✅ Schema 10 + 兜底策略 + 搜索界面 |
| 原生录音边界测试 | ⚠️ 轮询拆分与界面层级已完成；真实硬件测试仍未做 |
| GC 与产物引用 | ✅ `artifacts.source_sha` 计入引用；`derived/` 明确不回收 |
| 文档与报告 | ✅ 本报告 + README + CHANGELOG |

### 主要问题

三个真正的缺陷，按损失排序：

1. **流水线没有任何重复计费保护。** 答疑有闸门，`notes`/`cleanup`/`vision`/`summary` 没有。加上 `result_unusable` 被当作"廉价失败"，一次失败重跑就是真实的第二次计费。
2. **状态保存失败仍删除队列记录。** 这是 #22 的直接成因，而且它把一节课变成永远无法再被处理的状态。
3. **备份可以在校验前自称已验证。** 目录随后被清理，用户会相信有一份不存在的备份。

另外发现两个此前没人提过的问题：`artifacts` 表能用了但从来没人写（issue #19 的延伸），以及 FTS 索引虽然建好，**但整个应用里没有任何查询代码**——搜索功能本身不存在，不只是分词器不对。

### 核心改进

- 云端请求只有一个入口 `classroom_storage::begin_attempt`，它在一个 `IMMEDIATE` 事务里完成"读历史 → 判断 → 写 pending"。判断依据是**状态 + error_class**，不是单一的 `failed`。
- 任务收尾的两次写入（状态、队列记录）合并成一个事务。
- 备份变成两阶段：先登记 `pending`，全部校验通过才 `verified`。
- 执行历史和账单共用同一个 ID 与同一个事务，"这个阶段跑了"和"这次花了钱"不可能分叉。

---

## B. Bug 修复清单

### B1. 流水线绕过了云端请求闸门

- **原始问题**：`begin_stage_attempt` 只记录、不判断。上一次同指纹请求处于 `pending` 或 `unknown` 时，下一次照样发送。
- **根因**：闸门写在 `main.rs` 的 `cloud_gate` 里，只服务答疑；流水线在 `jobs.rs` 里另写了一套（记账但无判断）。两套规则，一套缺判断。
- **修复**：闸门下沉到 `crates/storage/src/attempt.rs`，`begin_attempt` 成为唯一入口，`main.rs` 与 `jobs.rs` 都调用它。`main.rs` 里的 `CloudGate` 枚举与 `cloud_gate` 函数删除（连同两条表达旧策略的测试）。
- **文件**：`crates/storage/src/attempt.rs`、`apps/desktop/src-tauri/src/main.rs`、`apps/desktop/src-tauri/src/jobs.rs`

### B2. 闸门的读写竞态

- **原始问题**：`cloud_gate(latest_attempt_for_fingerprint(...))` 与 `begin_attempt(...)` 是两次独立的 `Mutex<Connection>` 加锁。两个线程可以都读到"没有历史"，然后都插入 pending。
- **根因**：判断在事务外。
- **修复**：判断移进 `begin_attempt` 的 `IMMEDIATE` 事务。被拒绝时事务回滚（未写任何行）。
- **测试**：`two_threads_racing_the_same_request_get_exactly_one_admission` —— 两个连接、两个线程、同一指纹，断言恰好一个 `Allowed`，且表里只有一行。

### B3. `ResultUnusable` 被当作免费重试

- **原始问题**：`CloudErrorClass::terminal_state()` 把 `result_unusable` 归入 `Failed`；旧闸门对 `Failed` 一律放行。但这一类的语义是"服务商已经完成并计费，只是结果不可用"。
- **根因**：用状态判断费用，而不是用 `error_class` 判断。
- **修复**：闸门新增三种拒绝理由 `InFlight` / `Unresolved` / `AlreadyBilled`；`AlreadyBilled` 只能由用户显式确认解除，确认会记录为新状态 `acknowledged`。`unsettled_attempts` 同时列出这类记录，否则它就是一个看不见的死锁。
- **界面**：`TutorPanel` 对 `failed + result_unusable` 显示「已知会再收费，允许重发」，确认文案写明会产生第二次费用。
- **测试**：`a_billed_unusable_answer_blocks_until_the_user_acknowledges`、`an_acknowledgement_only_applies_to_a_billed_attempt`、`a_settled_row_with_no_error_class_is_not_assumed_cheap`

### B4. 任务状态保存失败仍删除队列记录（#22 的成因）

- **原始问题**：
  ```rust
  let _ = save(&db, &lesson);                              // 失败被吞
  let _ = db.execute("DELETE FROM jobs WHERE lesson=?1", …); // 照样删
  ```
- **根因**：两个写入不在一个事务里，且失败被显式忽略。
- **修复**：抽成 `settle_finished`，状态写入与删除同事务；`write_lesson` 失败则整个事务回滚，队列记录保留，下次启动继续恢复。
- **测试**：`a_status_write_that_fails_keeps_the_queue_row`（用触发器强制让 UPDATE 失败）验证了失败路径。

### B5. 调度槽位泄漏

- **原始问题**：释放槽位的 `slot.store(false, …)` 写在 `if let Ok(db) = state.db.lock()` 里面。数据库互斥锁中毒或该线程 panic 时，槽位永远占着，调度器静默减半。
- **修复**：`LaneSlot` 的 `Drop` 负责释放。
- **文件**：`apps/desktop/src-tauri/src/jobs.rs`

### B6. 卡住的课堂无人再管

- **原始问题**：启动只遍历 `jobs` 表。状态写着「处理中」但队列记录已经被删（B4 的结果）的课堂，永远不会被任何代码再看到。
- **修复**：`jobs::interrupted_lessons` 扫描 `status LIKE '处理中%' OR status = '等待恢复'` 且不在 `jobs` 里的课堂，改成「处理暂停 · 上次处理被中断」并清空 `active_step`。**只标记，不自动重跑**——重跑是用户决定。
- **顺序**：在 `converge_stale_attempts` 之后执行，保证等待服务商的阶段先变成 `unknown`，闸门会拒绝它。
- **测试**：`a_lesson_that_claims_to_be_processing_without_a_queue_row_is_marked_interrupted`、`a_lesson_with_a_queue_row_is_left_to_the_resume_path`、`a_finished_lesson_is_never_rewritten`

### B7. 中文搜索不可用

- **原始问题**：`unicode61` 不切中文。实测（真实库）：`MATCH 'We'` → 192 条，`MATCH '老师'` → **0 条**，而 `LIKE '%老师%'` 有 **13 条**。
- **第二个问题**：修好分词器也不够——**整个仓库没有任何一处查询 FTS 表**。搜索功能本身不存在。
- **修复**：Schema 10 重建索引为 `trigram` 并用 `rebuild` 回灌；新增 `crates/storage/src/search.rs`（三字以上走索引、一字两字走 `LIKE`、查询整体加引号避免 FTS 语法注入、片段按字符切）；新增命令 `search_lessons`；新增 `ContentSearch.tsx` 接到课程库页面。
- **测试**：8 条单元测试（含 `"`、`%`、`_`、`NEAR(`、`*`、`{` 等语法字符）+ 真实库上的迁移断言。

### B8. 备份先登记后校验

- **原始问题**：`record_backup` 在 `database/` 导出**之前**把状态写成 `verified`。那里失败时 `in_new_directory` 会删掉整个目录，留下一条指向不存在备份的已验证记录。
- **修复**：`register_backup`（`pending`，无清单）→ 快照 → 文件复制 → 导出 `global.db`/`library.db` → `verify_bundle`（逐字节重读）→ `mark_backup_verified`。`mark_backup_verified` 只接受仍在 `pending` 的行，找不到行就报错，不会凭空产生"已验证"。
- **测试**：`a_backup_row_starts_pending_and_only_this_code_may_verify_it`、`a_backup_is_pending_until_every_byte_has_been_checked`

### B9. 恢复不校验内容

- **原始问题**：只比对清单里文件哈希与快照哈希，不检查数据库自身。
- **修复**：先在 `.database-restore` 临时目录落地，再跑 `integrity_check`、`foreign_key_check`、清单里的逐表行数，全部通过才 `rename` 到正式位置。
- **测试**：`a_restore_refuses_a_bundle_whose_row_counts_disagree`（改动清单行数，断言错误信息点名是哪张表，且没有留下半个库）

### B10. `artifacts` 表空着

- **原始问题**：`publish_artifact` 只写文件。Schema 8 把表修好了，但没有任何调用点写入。
- **修复**：`register_lesson_artifacts` 在阶段发布后登记，`backfill_artifacts` 在启动时补齐历史。登记失败只记日志，不让阶段失败——文件已经发布，行可以补。
- **测试**：5 条（幂等、无库课堂不登记、非法哈希被拒、补齐幂等）

### B11. 阶段执行记录不写运行时

- **原始问题**：`stage_attempts` 只由历史迁移写入。排查"卡住的阶段"只能靠"某阶段缺席"反推。
- **修复**：`begin_attempt` 在同一事务里写入同 ID 的执行行（云端阶段）；本地阶段用 `begin_local_execution`；`finish_attempt` 顺带结算执行行；启动 `converge_stale_executions` 把 `running` 变成 `unknown`。
- **测试**：`a_cloud_request_and_its_execution_record_share_one_id_and_one_transaction`、`a_local_execution_is_recorded_without_touching_the_bill`、`a_execution_a_dead_process_left_running_converges_to_unknown`

### B12. 硬编码的 Schema 版本断言（测试债务）

- **原始问题**：多条测试写死 `assert_eq!(version, 8)`。Schema 一变就红，且 `rejects_future_schema_without_changes` 把"未来版本"写成字面量 `9`，意味着它从 Schema 9 起就在测一个非未来版本——**这条测试会通过，但它测的不是它声称的东西**。
- **修复**：改为 `SCHEMA_VERSION` 与 `SCHEMA_VERSION + 1`。
- **文件**：`crates/storage/src/schema.rs`、`apps/desktop/src-tauri/tests/cloud_attempts.rs`、`apps/desktop/src-tauri/tests/schema_migration.rs`

### B13. 阶段指纹不知道模型是什么（第二轮）

- **原始问题**：`FingerprintModel { id, revision: None, digest: None }`。指纹只记模型**名字**。同名换权重 → 指纹不变 → 所有阶段算"已完成" → 用户继续读到旧权重算出的笔记，**没有任何提示**。这是本项目"结果可追溯"承诺上的一个洞。
- **根因**：没有"模型身份"这个概念。`model_catalog` / `model_installations` / `model_usage_refs` 三张表从 Schema 5 起就存在，但**没有任何代码读写它们**。
- **修复**：
  1. 新模块 `crates/storage/src/model_identity.rs`：从目录内容算出身份。每个文件取 SHA-256，按路径（大小写不敏感排序）折叠成一个 digest，`revision` 取其前 16 位。
  2. 记录到 `model_catalog`（`sha256` → digest）与 `model_installations`（`state='verified'`，带 `verified_at`）。
  3. `RunMeta` 每轮读一次已测身份；`model()` 按阶段实际加载的模型填 `revision` / `digest`。
  4. 阶段 → 模型的映射写在 `stage_models()`，与 `workers/ai/worker.py` 对齐：`asr` → 按 profile 选 ASR 权重；`verify` → whisper + aligner（两个模型，折叠成一个摘要）；`speakers` → 分离模型。
  5. 新命令 `model_identities`（列出状态）与 `measure_model_identity`（测一个模型）。
  6. 界面：「模型和资源中心」新增「模型身份」表格，显示未测量 / 已测量 / 目录已变动，以及测量按钮。
- **诚实边界**：
  - **没测过的模型不带摘要**，界面明说「身份未测量」。不填猜测值。
  - **一个阶段需要的模型里只要有一个没测，整个指纹就不带摘要**——半份测量比没有更糟：它会声称知道模型，而换权重仍然漏过。
  - 本地 LLM 由 Ollama 在模型库之外提供，这一版无法识别，因此 `notes` / `cleanup` / `vision` / `summary` 的本地路径仍不带摘要。
  - 「目录已变动」只用目录 mtime 判断，抓得到"整个目录被替换/新增文件"，抓不到"原地改一个字节"。后者需要重新测量才能发现。
- **测试**：7 条（确定性、一字节差异、重命名、空目录拒绝、落库往返、未测为空、重测替换）+ 5 条接入测试（含 `swapping_the_weights_behind_one_model_invalidates_the_stage`）+ 1 条真实目录测量（`CLASSROOM_MODEL_DIR`，默认跳过，实测 0.86 秒）。
- **文件**：`crates/storage/src/model_identity.rs`、`crates/storage/src/lib.rs`、`apps/desktop/src-tauri/src/jobs.rs`、`apps/desktop/src-tauri/src/models.rs`、`apps/desktop/src/ModelCenter.tsx`

### B14. 孤儿回收少一处引用来源（第二轮）

- **原始问题**：`referenced_sha` 查三处（`assets.current_sha`、`asset_versions.object_sha`、`backup_objects.object_sha`），但 `artifacts.source_sha` 也是引用。一份笔记由某份素材派生、素材又从课堂上移除时，GC 会把那份原件当孤儿删掉，而产物仍然指着它。
- **修复**：四处来源一起查；`collect` 删除前本来就重新查一遍，因此自动覆盖。
- **顺带钉住一条边界**：`derived/` 从来不在回收范围内。产物被删会在索引里留下指向不存在文件的记录，恢复和导出都会断。现在有测试守着这一点（`nothing_under_derived_is_ever_scanned_for_collection`）。
- **文件**：`crates/storage/src/gc.rs`

### B15. 录音轮询的注释与代码不一致（第二轮）

- **原始问题**：注释写「正在录的时候不去扫恢复列表」，代码实际上每次 200ms 都调了 `recording_recoverable`，只是把结果丢掉。注释描述的是意图，不是行为。
- **修复**：拆成 `refreshStatus`（只读状态与电平）与 `refreshRecovery`（读目录）。录音中只轮询前者；进入页面、离开录音状态、恢复/导入/丢弃之后才调后者。
- **文件**：`apps/desktop/src/RecordingPanel.tsx`

### B16. 录音页的层级与交互（第三轮）

任务要求「UI 层级和 UX 交互逻辑优化」。下面是逐条判断和改动，全部在真实应用中验证过（截图见附）。

- **四个字段权重相同**。课程/标题是必填决策，日期默认今天，麦克风默认系统设备——平铺成四个等宽字段等于让用户在四个几乎都对的地方做选择，还把主按钮推到电平和按钮之后。
  → 课程 + 标题两列并排；日期与麦克风收进「更多设置」，摘要行直接显示当前值（`2026-12-01 · 麦克风阵列 (Realtek(R) Audio)`），不展开也知道选了什么。
- **待录时的电平块是死的**。0% 的条 + `--:--` + 一句「格式由设备决定，不做降采样」，占了半屏面积传递零信息，而且是工程师语言。
  → 缩成一条「麦克风检查」，提示改成能自我解释的一句：「说话时这条应该跟着动；不动就换一个麦克风」。计时器在待录时不显示。
- **录音中途看不到课程与标题**。表单在录音时隐藏，于是录 90 分钟想确认标题只能靠记忆。
  → 「正在录音」下面直接显示 `课程 · 标题`。
- **麦克风没收到声音时毫无提示**。用户录了一节课，回来发现全是静音。
  → 录了 3 秒还没听到任何输入，显示「还没有检测到任何输入，检查麦克风是否静音或被其他应用占用」。这是一次性确认而不是实时指示器：听到过就永久不再提示，避免每条音节间隙都闪。
- **录完必须二选一才能再录**。结果卡存在时整个表单不渲染，想连录两段得先创建课堂或丢弃。
  → 结果卡加「再录一段」。
- **刚停止的录音同时出现在结果卡和「未收尾」列表里**。同一段录音出现两次，看起来像刚录完的东西出了问题。
  → 恢复列表排除当前结果那一项。
- **「丢弃」和「创建课堂」同级**。丢弃是不可逆的，却和主操作一样显眼。
  → 降级为右对齐的文字级按钮。
- **「停止并保存」是红色填充**。红色让用户以为会丢东西；停止是正常操作。
  → 墨色按钮 + 红色方块图标（停止的通用语义），和「开始录音」同位同级，切换时不跳。
- **原生 `confirm` 暴露内部主机名**。WebView2 的对话框标题是 `tauri.localhost 显示`，而且阻塞整个应用。
  → 改成「删除录音 / 取消」两个并排按钮。中途试过「点一次变红、N 秒后复位」，放弃了：那种状态有一个看不见的倒计时，用户不知道还剩几秒；消歧义的办法是同时给出两个选择，不是把两次点击藏在同一位置。
- **`summary` 的焦点环画成第二层边框**。全局 `summary { width: fit-content }` 让摘要只占文字宽度，加上 `outline-offset: 2px`，焦点环变成卡片内一个与卡片无关的小框。
  → 两处摘要 `width: 100%`，焦点改用内嵌 `box-shadow`。
- **折叠头没有展开指示器**。`list-style: none` 去掉默认三角后没补，那行看起来就是普通文本。
  → 自绘 chevron，展开时旋转。
- **恢复条里的按钮被压成竖排**。`.recovery-row > div` 的竖排规则同时命中按钮容器。
  → `:not(.recovery-actions)`。
- **待录时右侧重复播报「待录」**。按钮本身已经写「开始录音」。
  → 只在准备中、收尾中这类用户没发起也看不出来的过渡态显示状态文字。
- **首帧闪一下空表单**。`status` 为 null 时被当作「未录音」。
  → `ready` 标志，读取设备期间显示「正在读取设备…」。
- **文件**：`apps/desktop/src/RecordingPanel.tsx`、`apps/desktop/src/style.css`

**验证方式**：release 构建 + 真实运行，逐态截图（待录 / 更多设置展开 / 录音中 / 结果卡 / 恢复条展开要做 / 删除确认）。测试录音在验证后已从 `recording-staging` 删除，目录为空；`jobs`、`cloud_requests`、`stage_attempts` 三项均为 0，5 节课未变动。

**未覆盖**：真实麦克风的音量、设备热插拔、蓝牙断开仍未在硬件上验证（§F 第 5 条），本轮改的是界面层级，不改变音频路径。

---

### B17. 录音模块的验收审计（第四轮）

任务书要求"从零开发原生录音模块"。**该模块已存在并在运行**——`recording/` 下 10 个文件、
约 105 KB 源码，是 2.2.0 的一部分（`c638e68` 的 merge commit 写着 `native microphone recording`）。
所以这一轮做的是按任务书逐条审计，补齐真实缺口，而不是重写。

审计结论：任务书 §14 的 11 条验收项里 8 条早已满足（含 90 分钟实录、内存零增长），
4 个真实缺口被找到并修掉。

#### 发现的缺口

1. **Tauri 2 的 ACL 挡住了所有事件。** 项目从来没有 `capabilities/` 目录。
   自定义命令不需要 ACL（所以一切看起来正常），但 core plugin 需要：
   `listen()` 报 `plugin:event|listen not allowed by ACL`。这意味着 §10.4 要求的
   六类事件**一条都发不到前端**。
   → 新增 `capabilities/default.json`，只开 `core:event:default` 与
   `core:window:allow-destroy`。

2. **录音中关窗口会静默中断。** `on_window_event` 只处理了 DragDrop，没有
   `CloseRequested`。§10.5 明确要求提醒。录音会变成 `.partial`，下次启动能恢复，
   但用户当场没有任何提示。
   → 拦截 + 事件 + 确认条；只拦第一次，第二次放行（窗口关不掉比丢一条可恢复的录音更糟）。

3. **检查点从不更新 Manifest。** `writer::checkpoint_manifest` 写了，但**没有任何调用点**。
   于是清单在整个录音过程中一直是 `captured_frames: 0`。
   这不是数据丢失，是**误报**：恢复时拿"清单帧数"和"文件帧数"比，记 0 会让每次崩溃都
   显示"文件比清单长了几十分钟"，那条提示就失去意义。
   → 写线程 flush 之后调用它；写之前检查 status 仍是 `Recording`，避免迟到的检查点把
   `completed` 改回 `recording`。

4. **收尾文件名是 `{id}.wav.wav`。** `with_extension("wav")` 作用在 `{id}.wav.partial` 上
   只替换 `.partial`。导入仍然能过（最后一个扩展名还是 wav），所以 import 测试抓不到。
   `stop()` 与 `recovery::prepare_for_import` 两处都有。
   → 用 `with_file_name` 构造。加了回归测试。

#### 一并实现的

5. **实时波形**（任务书 §2 的核心诉求，用户当场指出"现在的 UI 用户还以为是进度条"）。
   详见 `native-recording-adr.md` §7 与 B18。
6. **状态事件**：`recording-state` / `recording-level` / `recording-error` /
   `recording-completed` / `recording-recovery-available` / `recording-close-blocked`。
   `recording-progress` 没有单独做——进度就是 `written_frames`，它在 state 事件里。
7. **两条缺失的集成测试**：导入失败保留源文件、指定设备不存在时不回落到默认。

#### 设备校验的真机实证

§5.2 要求"不得在设备丢失后静默切换到另一个默认麦克风"。这条决定 `handy-recorder` 是拒绝
还是回落到默认，必须实测：

```
test a_named_device_that_does_not_exist_is_refused_not_substituted ... ok
test no_device_means_the_system_default_and_says_so ... ok
```

传一个不存在的设备名 → 报错，且暂存目录不留任何文件；不指定 → 用系统默认并报出设备名、
采样率、声道。**不回落。**

#### 有意偏离任务书的地方

| 任务书要求 | 实现 | 理由 |
|---|---|---|
| 波形走 Tauri Event | 前端 30fps 拉 `recording_waveform` | 推的模式前端一掉帧事件就积压，积压按序播放会让波形越滚越快，和真实录音脱节。拉的模式掉帧就是丢帧 |
| 六个事件含 `recording-progress` | 五个事件 + state 里带 `written_frames` | 进度不是独立数据，单独发是重复 |
| 组件拆分 6 个文件 | `RecordingPanel` + `RecordingWaveform` + `RecordingExitGuard` | 设备选择/电平/控制/状态是同一个状态机的四个视图，拆开要靠 props 互相同步 |

#### 状态

- 单元/集成：桌面 184 项通过（+7），存储 80 项，Python 32 项
- 真机验证：待录 / 录音中波形 / 停止 / 结果卡 / 删除确认 / 关窗口拦截 / 停止并退出，
  逐项截图
- 测试录音已从 `recording-staging` 清空；`jobs` / `cloud_requests` / `stage_attempts` 为 0，
  5 节课未变动
- 未做：拔 USB 麦克风实测、断电实测、待录时输入预览（见 §F）

### B18. 实时波形（第四轮）

用户指出：原来那条 8px 的水平电平条**看起来像进度条**。而且待录状态下它根本是死的——
那时 `Capture::open` 还没调用，没有采集，条永远是 0%。上一轮我在它下面写了
"说话时这条应该跟着动"，而那句话是假的。

#### 数据通路

```
音频回调（20ms 一块）
  → Level::from_samples（峰值 / RMS）
  → Waveform::observe（按帧数攒够 30ms 才落一格，窗口内取最大峰值）
  → 固定 256 格环形缓冲（约 7.7 秒）
  → recording_waveform 命令（快照，u32 千分位）
  → canvas 每帧 33ms 拉一次
```

**没有任何环节用随机数、CSS 动画、计时器或预设曲线。** 麦克风静下来，波形就真的塌回中心线。

#### 关键决定

- **窗口按帧数闭合，不按块。** 不同麦克风的 `frames_per_chunk` 差好几倍；按块计数会让
  波形密度随设备变化。
- **按有效帧推进时间轴，不按样本数。** 双声道一块的样本数是帧数的两倍，用样本数算会让
  滚动速度随声道数翻倍。
- **窗口取最大峰值，不取最后一块。** 否则一个短促的爆音会被紧跟其后的安静块盖掉。
- **0.35 次幂压缩。** 正常说话落在 0.05–0.3，线性映射会全贴在中心线附近；平方根也不够。
  0 仍然是 0，静音不会被抬起来。
- **环形缓冲固定 256 格。** 90 分钟录音和 10 秒占用一样——这条有测试
  （`the_buffer_never_grows_past_its_capacity`）。
- **canvas 而不是 DOM。** 一屏 500 多根竖线，做成节点等于每帧 500 次 React 协调。
- **快照存 ref 不存 state。** 每帧 setState 会让整个面板重渲染，正是要避免的抖动来源。

#### 视觉

深炭灰 `#242424`、中心线 `rgba(255,255,255,0.06)`、竖线 1px + 间隔 2px、峰值 `rgb(96..184)`
随新旧渐变、`devicePixelRatio` 缩放。不影响其他信息的注意力是刻意的：波形是"确认麦克风在
工作"，不是这一屏的主角。

#### 待录时

不画波形。没有采集时画任何东西都是假的。改成一句「开始录音后这里显示实时波形」+ 设备名。

**这是一个已知不足**：选错设备仍然要等到录了、看到波形才确认。真正的解法是待录时也开采集
做输入预览（复用 `Capture`，丢弃数据），但它要动会话生命周期，本轮没有扩进去。

#### 测试

6 条波形单元测试：窗口闭合、窗口保留最响时刻、容量固定、时间顺序、环形绕回后顺序、
RMS 与峰值分开。其中"环形绕回后顺序"是最容易写错的一条。
### B19. 模型迁移入口与迁移校验（第五轮）

任务书 §6.2 的最后一条：`migrate_models_to_shared()` 不能继续作为没有用户入口的
孤立函数。补入口时发现迁移路径上有一处会丢数据的问题，先修那个。

#### 会丢数据的那处

注释写着「校验用现有的 `verify_installed`（逐个文件的 sha256），不是比大小」，
代码实际是：

```rust
for id in MODEL_NAMES {
    if source.join(id).is_dir() && !shared.join(id).is_dir() { return Err(...) }
}
```

只检查目标目录**存不存在**。磁盘满导致某个 `.bin` 只拷了一半时，目录存在 → 校验通过
→ **删掉源目录**。用户的 14.5 GB 模型只剩一个截断的副本。

而 `verify_installed` 也不适用于这个场景：它需要下载器生成的 `Manifest`，手放的模型
没有清单。所以那句注释是双重错的——既没被调用，也不能被调用。

#### 现在

- `preview_model_migration()` 只读地算文件数、字节数、目标盘剩余空间、能否迁移。
  空间用 `GetDiskFreeSpaceExW` 取（手写三个 `unsafe`，不加依赖）；拿不到返回 `None`，
  「不知道」不等于「够」。
- `verify_copy()` 复制后逐个文件比对相对路径与大小。不比内容哈希：`fs::copy` 要么完整
  要么报错，真正的失败是截断和缺文件，都被大小比对抓住；把 14.5 GB 再读一遍算 sha256
  要好几分钟，§12 明确要求不重复计算未变化的哈希。
- 校验失败**不删源**，错误信息带上具体文件。
- 命令 `preview_models_migration` / `migrate_models`。库根由后端取 `Store.root`，
  不接受前端传路径——那是任意路径探测原语。
- 界面在「设置 → 模型和资源中心 → 模型库位置」。

#### 测试

4 条新测试：

| 测试 | 守什么 |
|---|---|
| `a_preview_reports_real_numbers_and_space` | 文件数/字节数是遍历出来的，不是估的 |
| `a_preview_refuses_when_both_sides_hold_models` | 两边都有模型时拒绝并说明原因 |
| `a_truncated_copy_is_caught_and_keeps_the_source` | 截断和缺文件都报错，源目录保留 |
| `a_link_inside_the_model_tree_is_refused` | 目录树列出正常（链接分支见 `copy_tree`） |

#### 未验证

**入口的界面没有目视验证。** 应用默认窗口高 1247px，屏幕 1080px，「设置」在侧边栏
最底部落在屏幕外；把窗口移到屏幕外之后鼠标键盘输入会被别的窗口抢走（实测 `keypress`
送到了 `cmd.exe`）。Rust 侧有测试，前端 `tsc --noEmit` 与 `vite build` 通过，
但**没有在真实窗口里点过一次这个按钮**。

要验证：窗口高度调到 900 以下，或换 1440p 屏幕。这条如实记在 §F。
### B20. 发布准备：清理与验证脚本（第六轮）

#### 编译零警告

清掉 17 类 `dead_code` / `unused` 警告。判断标准是「删掉它会不会丢信息」：

**删掉的（真的没人用）**

| 项 | 为什么可以删 |
|---|---|
| `RecordingError::DeviceLost` / `DroppedAudio` 变体 | 从未构造。设备丢失与缓冲溢出的真实路径走 `StopResult.warning` 与 `manifest.interrupted_reason`——那两种情况录音**是成功的**，只是不完整；用 `Err` 表达会让调用方把可恢复的音频当失败扔掉 |
| `writer::checkpoint_manifest` | 被 `write_checkpoint` 取代，留着是两套并行写法 |
| `capture::StopOutcome::is_clean`、`CaptureCounters::samples` | 零引用 |
| `RecordingManager::data_root` | 零引用 |
| `RecordingError::leaves_recoverable_audio` | 随上面两个变体一起失去意义 |
| 4 处 unused import、1 处多余 `mut`、2 处未用变量 | 机械清理 |

**保留并标注的（承载语义，但当下没有调用点）**

| 项 | 为什么留 |
|---|---|
| `Recoverable::can_save` | 测试在用；而且它是"什么算能救"的唯一定义 |
| `Manifest::is_complete` | 任务书「不允许把存在丢帧的录音显示为完整成功」的书面形式 |
| `State::may_hold_audio` | 状态机的性质，不是某处实现细节 |
| `schema_v7::DEFERRED_TABLES` | 记录 `jobs` 表为什么没按 Schema 5 目标结构重建 |

#### 两处自己造成的回归（已修）

清理时用脚本按起止标记切割代码块，`recovery.rs` 与 `capture.rs` 各留下一段孤立的
文档注释，`session.rs` 更严重——切 `is_complete` 时把整个 `Manifest` 结构体带走了
（311 行掉到 232 行）。`session.rs` 本轮只有这一处改动，`git checkout HEAD` 恢复后
改用"保留 + `#[allow]`"，没有重做切割。

教训记在这里：**按文本标记批量删代码是不可靠的**，标记在相邻上下文里重复一次就会切错。
后续这种清理要么逐处 `edit`，要么改完立刻 `cargo check`。

#### 验证脚本

`scripts/release/verify-release.ps1`：15 项检查串成一个命令，逐项 PASS/FAIL/SKIP，按失败数返回退出码。

```
1  环境（分支、无运行实例）
2  五个版本文件一致
3  编译零警告（desktop + storage）
4  Rust 桌面测试 / 存储测试 / Python 测试
5  npm ci / tsc / 前端构建
6  Release 构建
7  E2E（18 场景）/ 槽位测试
8  产物（exe 大小、当前版本安装包的 SHA256）
```

写它的时候踩了三个坑，都在脚本里修掉了：

- `check-versions.ps1` 用了 PowerShell 7 语法，5.1 解析期就报错 → 脚本开头拒绝低版本
- 用 `✗` 符号判断"只失败在 tag"受控制台代码页影响 → 改成匹配具体失败描述，并排除汇总行
- 槽位测试是 PowerShell 脚本，塞进 `cmd /c` 会报 `'.' is not recognized` → 改走 `pwsh -File`

**最终结果：PASS 15 / FAIL 0 / SKIP 0。**

#### 人工清单

`docs/architecture/release-manual-tests.md`：8 组 40 项，每项标了「阻塞 / 重要 / 参考」。
**全部为「未测」**——这是发给发布前执行的，不是已经完成的结果。

发布判定规则也写在里面：阻塞项全 PASS 才能发正式版；只有 F 组（识别质量）未测可以发预发布版，
但发布说明必须写明。
## C. 架构变更

### 任务调度

- 收尾变成单事务 `settle_finished`。
- 槽位用 `Drop` 释放。
- 启动多了一步 `interrupted_lessons` 扫描。

### 云端请求

唯一的入口：

```
begin_attempt(db, request)              // IMMEDIATE 事务
  ├─ 读同指纹最近一次尝试
  ├─ gate(previous) -> Option<CloudBlock>
  ├─ 拒绝：回滚，返回 Blocked { reason, previous }
  └─ 允许：写 cloud_requests(pending) + stage_attempts(running)，同一 id，提交
```

| 上一次尝试 | 判定 | 依据 |
|---|---|---|
| 无 | 允许 | — |
| `pending` | `InFlight` | 状态 |
| `unknown` | `Unresolved` | 状态 |
| `abandoned` / `acknowledged` | 允许 | 用户决定 |
| `succeeded` | 允许 | 同一问题再问一次是合法的，账本保留两行 |
| `failed` + `pre_send` | 允许 | 证明没离开本机 |
| `failed` + `rejected` | 允许 | 服务商明确拒绝，未推理 |
| `failed` + `result_unusable` | `AlreadyBilled` | 已计费 |
| `failed` + 无 `error_class` | `Unresolved` | 解释不了，按贵的读 |

**已知偏离**：任务书要求 `succeeded` 时"复用已有结果"。账本不存答案正文，因此无法复用；答疑路径维持"再问一次就再发一次"，流水线路径由阶段指纹复用（本来就不重算）。这一条记在 §F。

### Stage Attempts

`stage_attempts` 现在是所有物理执行的权威记录：

- 云端阶段：与 `cloud_requests` 同 ID、同事务。
- 本地阶段：`begin_local_execution` / `finish_execution`。
- 结算互斥：`WHERE state='running'`，重放不会把失败改成成功。
- 启动收敛：`running` → `unknown` + `error_class='interrupted'`。

### Artifact

`publish_artifact`（写文件）保持不动；新增 `register_artifact` / `register_lesson_artifacts` / `backfill_artifacts`。顺序固定为"文件先落地、索引后写、索引失败可补齐"。

### Model Store

未改动本轮代码。已具备：`storage.models.root` 可配、junction 识别、零拷贝登记（本机 14.5 GB 未复制一个字节）。缺口见 §F。

### Backup & Restore

清单 v2 新增字段：`backup_id`、`schema_version`（**取自快照自身**而非编译期常量）、`backup_scope`、`created_at`、`source_library_id`、`databases`（每个额外库的哈希）、`counts`（逐表行数）、`external_refs`（路径 / 哈希 / `included` / `missing`）、`models_required`。

v1 清单仍可读、可恢复（`a_version_one_bundle_still_restores`）。

### FTS

Schema 10 重建 `notes_fts` / `transcript_fts` 为 `trigram` + `rebuild`。查询策略在 `search.rs`，`Strategy::Index` / `Substring` 会随结果返回，界面标注。

### Recording

未改动。缺口见 §F。

---

## D. 数据库变更

| 版本 | 变更 | 迁移安全 |
|---|---|---|
| 9 | `cloud_requests.lesson_id` / `asset_id`（软引用，无外键）+ 索引 | 加空列，历史行为 NULL |
| 10 | 两个 FTS5 索引重建为 trigram 并回灌 | DROP/CREATE + `rebuild`，幂等 |

- 新库与旧库的最终结构相同（`a_fresh_library_and_a_migrated_one_agree_on_every_column`）。
- 迁移仍在单个 `IMMEDIATE` 事务内，失败整体回滚（`failed_backfill_rolls_back_schema_and_leaves_recovery_copy` 通过）。
- 迁移前快照仍然生成。
- **回滚策略**：不可逆。旧版本应用会拒绝打开 Schema 10 的库；库内旧数据库保留在 `<课堂库>/database/classroom.db`。
- **真实数据验证**：用 SQLite backup API 复制真实库（5 节课 / 16 条云端记录 / 39 条执行记录 / 317 条笔记 / 654 段转录 / 5828 段说话人），跑 8 → 10：

  ```
  test a_real_v8_library_upgrades_to_the_current_schema_without_losing_a_row ... ok
  ```

  断言包括：逐表行数不变、`lessons.data` 一字节未改、`integrity_check ok`、`foreign_key_check` 无违规、历史账本行 `lesson_id` 为 NULL、索引与内容一致。

---

## E. 测试报告

### 基线（改动前，`main@c638e68`）

```
cargo test --locked --manifest-path apps/desktop/src-tauri/Cargo.toml --bins --tests
-> 143 passed; 0 failed; 5 ignored

python -m unittest discover -s tests/integration -v
-> Ran 32 tests, OK
```

存储 crate 的测试基线当时没有单独测量（那条命令只跑桌面 manifest）。

### 改动后

```
cargo test --locked --manifest-path apps/desktop/src-tauri/Cargo.toml --bins --tests
-> 188 passed; 0 failed; 8 ignored        (+45)，编译零警告

cargo test --manifest-path crates/storage/Cargo.toml
-> 80 passed; 0 failed; 6 ignored

python -m unittest discover -s tests/integration
-> Ran 32 tests, OK

npm --prefix apps/desktop run build       (tsc --noEmit && vite build)
-> ✓ built, 67 modules

node tests/e2e/desktop.mjs
-> PASS: native window, picker cancellation and import, SQLite, playback,
   failed inference, checkpoint resume with synthetic model responses,
   evidence links, confirmed task retention, measured progress validation and
   legacy worker fallback, transcript modes, compact drawer focus, theme,
   curated study notes and scoped tutor and cancelled cloud consent,
   legacy notes, archive / restart / restore, deletion and original preservation

./tests/integration/update-slots.ps1 -BuildDirectory ./apps/desktop/src-tauri/target/release
-> PASS: program activation, managed Windows startup, lock lifetime, contract
   mismatch, queue protection, damaged-slot recovery, manual data preservation
   and future schema refusal

./scripts/release/build-windows.ps1
-> release profile built in 4m09s; NSIS bundle 12.42 MiB;
   unified installer 12.41 MiB, SHA-256 2644F0E7F0EA439C3248FFE54C11EEDED3FD41FA9C61F27F545065D46C310965
```

### 两处验收一开始跑不起来，原因不是产品

这两条第一次都是 FAILED，值得记下来，因为失败信息指向了错误的方向。

1. **E2E 报「WebView2 page did not open (exit=0)」。** 真实原因：这台机器上有一个正在运行的已安装实例，`tauri_plugin_single_instance` 让夹具进程把请求交给它然后正常退出（exit 0），所以永远不会开窗。关掉已运行实例后同一命令直接通过。已运行实例空闲（无任务、无录音、无未决请求），关闭前确认过。

2. **`update-slots.ps1` 连续四次失败，四次原因都不同，每一层都把下一层挡住：**

   | 报错 | 真实原因 |
   |---|---|
   | `'KeySize' is a ReadOnly property` | `RSA::Create()` 返回的实现不允许后赋 `KeySize`，应把位数传给工厂 |
   | `You cannot call a method on a null-valued expression` | 健康检查日志为空时 `Get-Content -Raw` 返回 `$null`，`.Trim()` 抛错，把真正的失败信息吞掉 |
   | `health check failed with exit .` | Windows PowerShell 5.1 下 `Start-Process -PassThru` 读不到 GUI 子系统子进程的 `ExitCode` |
   | `desktop startup failure (exit )` | 同上，`launch-classroom.ps1` 里两处 |

   最后一层意味着：**在这台机器的 PowerShell 5.1 下，这套发布工具从来没读出过一次真实退出码**。健康检查通过和失败看起来完全一样。修法是改用 `[Diagnostics.Process]::Start` 并**在 `Dispose` 之前**读 `ExitCode`（`Dispose` 会释放读它所需的句柄）。

   修完这四处，同一命令通过。

这三处工具链缺陷原本不在任务书里，但它们挡住了任务书要求的验收命令，所以一并修了。

### 新增测试（按修复项）

| 修复 | 测试数 | 代表用例 |
|---|---|---|
| 云端闸门 | 10 单元/集成 | `two_threads_racing_the_same_request_get_exactly_one_admission` |
| 执行记录 | 3 | `a_cloud_request_and_its_execution_record_share_one_id_and_one_transaction` |
| 任务收尾 | 4（`jobs.rs` 内） | `a_status_write_that_fails_keeps_the_queue_row` |
| 诊断报告 | 7 | `the_report_carries_no_lesson_text` |
| 备份 | 4（存储）/ 4（集成） | `a_restore_refuses_a_bundle_whose_row_counts_disagree` |
| FTS | 8 | `a_two_character_chinese_query_falls_back_and_still_answers` |
| 产物索引 | 5 | `the_backfill_indexes_what_a_lesson_already_claims` |
| 模型身份 | 8 | `swapping_the_weights_behind_one_model_invalidates_the_stage` |
| GC 引用 | 2 | `an_object_only_an_artifact_points_at_is_not_an_orphan` |
| 真实库升级 | 1（ignored） | `a_real_v8_library_upgrades_to_the_current_schema_without_losing_a_row` |
| 真实模型目录测量 | 1（ignored） | `a_real_model_directory_can_be_identified` |

### 故障注入

实际构造并验证的故障：

| 故障 | 怎么做 | 结果 |
|---|---|---|
| 两个并发请求 | 两个连接 + 两个线程 | 恰好一个被放行 |
| 写 pending 后进程被杀 | 关闭连接不结算，重开 | 收敛为 `unknown`，闸门拒绝重发 |
| 服务商返回后、保存结果前被杀 | 同上（pending 行） | 同上 |
| 状态保存失败 | 触发器 `RAISE(ABORT)` 拦 UPDATE | 队列记录保留，事务回滚 |
| Worker 丢失 | `WorkerLost` 终态 | `Unresolved`，不自动重发 |
| 已计费但结果不可用 | `ResultUnusable` 终态 | `AlreadyBilled`，需用户确认 |
| 备份未完成 | 直接测两阶段 API | `pending` 行，无清单、无校验时间 |
| 恢复内容不符 | 改清单行数 | 拒绝并点名表名，不留半个库 |
| 库外资料缺失 | 备份后删除原件 | 恢复成功但点名缺失项 |
| 旧格式备份 | 手工构造 v1 清单 | 恢复成功，笔记修订保留 |
| 换模型权重 | 同一模型名，改一个字节后重算身份 | 阶段指纹改变，`fingerprint_reuses` 为 false |
| 模型只测了一半 | 只登记 verify 需要的两个模型中的一个 | 指纹不带摘要，不声称知道模型 |

**没有做到**：真实的"备份进行到一半杀掉进程"。因为在本机创建符号链接需要管理员权限，而 junction 需要额外依赖。改为直接测两阶段 API 的不变量（B8），这是诚实的替代，不是等价物。

### 真实硬件测试

**未执行。** 本轮没有触碰录音代码。

### 性能

本轮没有做性能优化，也没有测量新的性能数据。唯一相关的事实：`search` 在最大真实库（260 条笔记 / 654 段转录）上的一字/两字查询走全表 `LIKE`，实测为毫秒级以下的手工观察，**没有正式基准数据**。

---

## F. 未解决问题

按影响排序。

### 1. 模型身份需要用户手动测一次（第二轮已提供能力）

阶段指纹现在**可以**带上模型内容摘要，但前提是这个模型被测量过。没测过的模型不带摘要，换权重仍然不会被发现——差别在于界面现在明确写「身份未测量」，不再假装在追踪。

之所以不是自动的：本机模型库 14.5 GB / 44 117 个文件，读一遍要几分钟。放到启动路径上会让每次开应用都卡住。这是一个产品决定，当前选择是"显式操作 + 状态可见"。

**本地 LLM 仍然无法识别**（Ollama 在模型库之外），所以 `notes` / `cleanup` / `vision` / `summary` 的本地路径没有摘要。

### 2. 待录时没有输入预览

波形只在录音中出现。选错麦克风要等录了、看到波形才发现——由"录了 3 秒还没检测到输入就
提醒"部分补偿，但那是在录音开始之后。

**要做对需要**：待录时也 `Capture::open` + `start`，把数据丢进一个不算时长的"试听"模式，
停止时不 finalize。这会动会话生命周期（状态机要加一个 `Preview`），本轮没有扩进去。

### 2b. 模型迁移入口的界面未目视验证（issue #20 已实现，未验证）

入口、命令、预览、真实校验都做了（见 B19），`function is never used` 的警告也消失了。
没有验证的是**那个按钮本身**：应用默认窗口高 1247px 而屏幕 1080px，「设置」在侧边栏
最底部、落在屏幕外；把窗口移到屏幕外之后鼠标键盘输入会被别的窗口抢走（实测
`keypress` 送到了 `cmd.exe`）。

Rust 侧有 4 条测试，前端 `tsc --noEmit` 与 `vite build` 通过，但**没有在真实窗口里
点过一次**。要验证：窗口高度调到 900 以下，或换 1440p 屏幕。

### 3. `derived/` 的产物从不被回收

这不是遗漏，是有意的：产物删除需要"按引用计数删除"的设计（谁还在引用、备份里有没有、恢复后还能不能用），那还没做。现状是一个文件都不碰，有测试守着。

### 4. 备份期间与 GC / 文件修改的协调（任务书 §4.4）

现状依赖调用方保证"备份期间不改动课堂库"，代码里没有任何强制。没有跨文件系统与数据库的原子保证，也没有暂停 GC 的开关。

### 5. 录音设备异常没有真实硬件验证（任务书 §8.3）

拔 USB 麦克风、蓝牙断开、缓冲溢出等场景没有测试。轮询已经拆分（B15），但设备异常本身仍只有单元与恢复逻辑测试。

### 6. 搜索的扩展性上限

一字/两字查询是 `LIKE` 全表扫描。当前规模没问题，但它不是可以随库增长而保持的方案。改成 bigram 索引或外部分词是后续工作。

### 7. `cargo fmt --check` 在基线上就是失败的

仓库从来没有整体格式化过（`main.rs` 全文是紧凑写法）。任务书把 `cargo fmt --check` 列进验收命令，但它现在必然失败，且失败位置包括大量本轮没碰过的文件。

**没有执行全仓库格式化**：AGENTS.md 明确禁止在功能 PR 里夹带无关格式化，那会让改动变成数万行、并把真实改动埋掉。

### 8. E2E 与槽位测试要求「没有其他实例在运行」

两条验收都需要应用不在运行时才跑得起来，因为它们都要启动自己的实例。这不是缺陷，是 `single_instance` 的必然结果，但**CI 和本地机器的条件不同**：CI 上没有人开着应用，本机很可能有。跑之前先确认没有 `classroom-companion` 进程。

### 9. 其他

- `crates/storage/src/library_backup.rs` 与 `source.rs` 各有一个 `use … save` 未使用（本轮之前就存在）。
- `schema_v7::DEFERRED_TABLES` 未被使用（本轮之前就存在）。
- `library.rs:194` 的 `mut db` 冗余（本轮之前就存在）。
- `models::migrate_models_to_shared` / `copy_tree` / `MigrationReport` 编译期警告 `never used`（issue #20，见上）。

---

## G. 发布建议

### 当前是否可以发布

**不建议立即发布正式版。** 可以发一个修复性质的预发布，理由：

- 修掉的三件事（重复计费、状态卡死、备份误导）都是会直接伤到用户的。
- 但 §F 的第 1、2 项意味着"结果用了哪个权重"仍然不可知，而这是本项目的核心承诺（可追溯）。
- 真实课堂识别质量依旧没有实测数据。

### 建议版本号

`2.2.1`（patch）。理由：没有新增用户可见的产品功能（搜索是一个例外，但它是补齐而不是扩张），没有破坏性接口变化，Schema 升级是内部的。

### 发布前剩余工作（按必要性）

1. 确认迁移在**用户真实库**上升级成功（本轮只在副本上验证，这是方法论要求，不是缺陷）。
2. 决定 issue #20：给模型迁移一个入口，或在文档里标成内部工具。
3. 决定要不要测一次模型身份再发版——不测的话，`CHANGELOG` 里那句"需要手动测一次"就是用户唯一的提示。

### 关于 Issue

本轮**没有**改动 GitHub 上任何 Issue 的状态（未被授权）。对应的修复情况：

| Issue | 状态 |
|---|---|
| #17 老库升级 E2E | 部分解决：新增真实库升级测试（手动触发）；E2E 层面仍无"有数据的库升级"场景 |
| #18 中文全文搜索 | 解决：Schema 10 + 搜索功能 + 界面 |
| #19 Artifact Registry | 解决：发布后登记 + 启动补齐；`source_sha` 也计入 GC 引用 |
| #20 模型迁移入口 | 未解决：本轮只确认了"没有任何调用点"这一事实 |
| #21 jobs 保留 v1 结构 | 未动（记录性问题） |
| #22 课堂处理异常中断 | 根因已修（B4/B6），并新增只读诊断；那节卡住的课**没有被自动修复**，需要用户点「继续处理」 |

---

## H. Git Diff 总结

分支：`fix/reliability-2.2.x`（基于 `c638e68`）。未提交、未推送、未创建 PR。

### 修改（24 个文件）

```
CHANGELOG.md                                      +36
README.md                                         +46 −?
apps/desktop/src-tauri/src/jobs.rs                +371
apps/desktop/src-tauri/src/library.rs             +17
apps/desktop/src-tauri/src/main.rs                +226 −?
apps/desktop/src-tauri/tests/cloud_attempts.rs    +581
apps/desktop/src-tauri/tests/library_backup.rs    +113
apps/desktop/src-tauri/tests/schema_migration.rs  +178
apps/desktop/src/LibraryView.tsx                  +11
apps/desktop/src/TutorPanel.tsx                   +21
apps/desktop/src/hooks/useTutorSession.ts         +30
apps/desktop/src/main.tsx                         +1
apps/desktop/src/style.css                        +59
apps/desktop/src/types.ts                         +9
crates/storage/src/artifact.rs                    +220
crates/storage/src/attempt.rs                     +447
crates/storage/src/lib.rs                         +18
crates/storage/src/library_backup.rs              +620
crates/storage/src/schema.rs                      +33
scripts/release/launch-classroom.ps1              +44 −?
scripts/release/stage-candidate.ps1               +46 −?
tests/integration/update-slots.ps1                +35 −?
```

### 新增（7 个文件）

```
crates/storage/src/schema_v9.rs      Schema 9：账本补 lesson_id / asset_id
crates/storage/src/schema_v10.rs     Schema 10：FTS 换 trigram 并回灌
crates/storage/src/search.rs         中文全文搜索（索引 + 子串兜底）
crates/storage/src/model_identity.rs  模型身份（目录内容摘要）
crates/storage/src/diagnose.rs       单节课只读诊断
apps/desktop/src/ContentSearch.tsx   搜索界面
docs/reports/reliability-hardening-report.md  本报告
```

### 删除

没有删除文件。删除的代码块：

- `main.rs`：`CloudGate` 枚举、`cloud_gate` 函数、两条表达旧策略的测试、`attempt()` 测试夹具。
- `library_backup.rs`：`record_backup`（被 `register_backup` + `mark_backup_verified` 取代）。
- `attempt.rs`：`NewAttempt`（调用方提交 attempt_id / retry_of 的旧结构）被 `NewCloudRequest` 取代。

---

## 附：这一轮的取舍

值得单独说一句，因为它是本轮最容易搞错的地方。

**升级到 Schema 10 是不可逆的。** 用户点开一个新版本之后，旧版本就再也打不开这个库。本轮之所以敢这么做，是因为：

- 迁移前仍生成快照；
- 迁移在单个事务里，失败整体回滚；
- 在真实库的副本上验证过（行数、内容、完整性、外键）；
- 库内旧数据库保留在 `<课堂库>/database/classroom.db`。

但 `schema_v10.rs` 里有一条只有跑起来才会暴露的陷阱：`CREATE VIRTUAL TABLE ... content='notes'` **不会**自动读取内容表。少了 `INSERT INTO notes_fts(notes_fts) VALUES('rebuild')`，新索引是一张正确但空白的表，所有搜索静默返回空。

单元测试没抓到它，因为测试是在建表**之后**插入行的，触发器把索引填上了。只有迁移路径——库里已经有数据——才会踩到。这条是因为在真实库副本上跑断言才发现的，也是为什么 §E 里那条 ignored 测试值得存在。



