# Storage 2.1 — Architecture Consistency Review

- **状态**：审查完成，含 3 处已发现的内部冲突
- **范围**：`docs/architecture/*-2.1.md` 全部 13 份
- **日期**：2026-11-29

---

## 0. 审查方法与结论

**方法**：不重读文档，而是把十五个问题当作探针，看设计在回答它们时是否自相矛盾。

**结论**：主要结构自洽，但发现 **3 处真实冲突**（§16），其中 1 处必须在 PR A 之前解决。

---

## 1. 全局 SQLite 如何安全管理多个 Library？

**结论**：通过 `libraries` 表登记 + `library_id` 外键隔离 + 状态机管理可达性。

**技术依据**：
- 所有 Library 相关表都有 `library_id` 外键，`ON DELETE CASCADE`
- `libraries.state` 四态（`online`/`offline`/`moved`/`removed`）
- `libraries.volume_id` 用卷序列号识别盘符变化

**风险**：删一个 Library 会级联删除它的所有课堂记录，即使对象文件还在。

**解决方案**：删除 Library 是**两阶段**——
1. 先标 `state = 'removed'`（记录还在，UI 不显示）
2. 用户确认"同时删除文件"才真正 `DELETE` 行 + 删目录

**验收标准**：删除一个 Library 后，其他 Library 的课堂数量、笔记数、对象数完全不变。

---

## 2. 单一数据库会不会成为性能瓶颈？

**结论**：在十万行量级不会；会，如果长任务持有事务。

**技术依据**：
- 实测单节课最大：1190 段 speaker + 193 段 ASR
- 100 节课 ≈ 119,000 段
- 现有 `cleanup` stage 实测跑 **1,270,436 ms**（21 分钟）

**风险**：如果 AI 任务的结果在一个事务里批量写入，那个 21 分钟里所有写操作都会排队。

**解决方案**：
1. **单写者 + 短事务**：每个 stage 完成就提交，不累积
2. `busy_timeout = 5000` 让读等待而不是立即失败
3. WAL 让读不阻塞写

**验收标准**：测试 D15（一个连接持锁 5s，另一个在 5s 内等到）；测试 D16（10 万行查询 < 50ms）。

**未覆盖**：如果有并行处理多个课堂的需求（当前没有），单写者会成瓶颈。届时需要写入队列而非连接池。

---

## 3. Library 离线时，数据库应该如何表现？

**结论**：元数据可读，对象不可读，状态为 `offline`，不报错。

**技术依据**：
- 课堂列表读 `lessons`（数据库内），不触碰文件
- 打开课堂才读 `objects`，此时失败
- `object_locations.state = 'missing'`

**风险**：用户看到课堂列表正常，点进去才失败，会以为是 bug。

**解决方案**：
- Library 列表页显示状态图标
- 离线 Library 的课堂条目置灰 + 提示"需要插入磁盘"
- **不**在启动时扫描所有对象（太慢），只在打开时校验

**验收标准**：拔掉外置盘后打开应用，课堂列表正常显示，点击提示插盘，不崩溃。

---

## 4. Library 移动后如何重新定位？

**结论**：`root_path` 失效 → `state = 'moved'` → 用户选新位置 → `volume_id` 辅助识别。

**技术依据**：`GetVolumeInformationW` 取卷序列号；同序列号 = 同一块盘，可自动修正。

**风险**：用户在另一块盘上建了同名目录结构，`volume_id` 不同 → 明确提示而不是强行匹配。

**解决方案**：定位时校验新目录下有 `objects/`；抽样校验 3 个对象的 hash。

**验收标准**：移动目录后，点"重新定位"，选择新路径，所有课堂可正常打开。

---

## 5. 全局数据库和 Library 文件如何保证一致？

**结论**：**不能保证强一致**，只能保证"不一致时能发现"。

**技术依据**：
- 数据库与文件系统没有共同事务
- 内容寻址让对象不可变，减少了一类不一致（对象内容不会变）

**风险**（四类不一致）：

| 类型 | 表现 | 检测 |
|---|---|---|
| 有记录无文件 | 打开失败 | `object_locations.state = 'missing'` |
| 有文件无记录 | 孤儿，占空间 | 启动扫描 + GC Dry Run |
| 引用断裂 | `current_sha` 指向不存在的对象 | `PRAGMA foreign_key_check` |
| 版本错乱 | `asset_versions` 与 `current_sha` 不符 | 一致性查询 |

**解决方案**：
1. **写入顺序固定**：先发文件，再写库（失败留下孤儿，可检测）
2. **`storage_operations` 记录进行中的操作**，崩溃后据此补记录或清理
3. **打开时轻量校验**：大小 + 首尾 1 MB

**验收标准**：在写入的任意时刻 kill 进程，重启后 `PRAGMA integrity_check = ok` 且没有"未标记的缺失"。

---

## 6. Object Store 的共享与隔离如何选择？

**结论**：每 Library 独立（Q5 建议 A）。

**技术依据**：见 `storage-architecture-2.1.md` §2.1 的五场景权衡表。

**风险**：跨 Library 的重复内容会存两份。

**解决方案**：接受。理由：优先级把空间优化排在最后。

**验收标准**：建两个 Library，各自导入同一份录音，两个 Library 目录各有一份，互不干扰。

---

## 7. Asset 和 Artifact 如何避免重复存储？

**结论**：两者都走内容寻址，同一个 `objects` 表。

**技术依据**：
- `assets.current_sha` → `objects.sha256`
- `artifacts.object_sha` → `objects.sha256`
- 同一内容被 asset 和 artifact 引用 → `objects` 只有一行

**风险**：一个音频文件和一个 JSON artifact 理论上可以有相同的 hash（实际上不可能，但约束上没阻止）。

**解决方案**：`objects.media_kind` 区分；同一 hash 不同 `media_kind` 时报警（说明有 bug）。

**验收标准**：导入一个文件后，同一内容再作为 artifact 发布，`objects` 仍只有一行，`object_locations` 也只有一行。

---

## 8. 人工笔记如何避免被 AI 覆盖？

**结论**：`note_revisions.origin` 区分 `ai`/`human`/`merged`；AI 永远新建 revision，不修改已有的。

**技术依据**：
- `note_revisions` 只追加
- `notes` 表按 `revision_id` 分组
- 读取时取"最新 human 或 merged"（业务规则）

**风险**：如果 AI 重新生成，UI 显示的是新 revision，用户看不到自己的人工修改了。

**解决方案**：
- UI 必须显示"当前显示的是 AI 版本，你有 3 条人工修改"并提供切换
- 合并（`origin = 'merged'`）必须由用户触发，不能自动

**这条必须写进 UI 设计**——`storage-ui-ux-2.1.md` 目前没写。**这是审查发现的缺口之一。**

**验收标准**：AI 重新生成 3 次后，`note_revisions` 有 3 条 AI + N 条 human，人工内容一字不改。

---

## 9. SQLite WAL 如何进入一致备份？

**结论**：用 `create_database_snapshot`（SQLite 的 backup API），不是复制文件。

**技术依据**：
- 现有 `backup.rs:15` 已实现
- 快照后 `PRAGMA journal_mode = DELETE`（`backup.rs:64`），脱离 WAL
- `PRAGMA integrity_check`（`backup.rs:70`）

**风险**：直接复制 `classroom.db` 会丢失 WAL 里未 checkpoint 的事务。

**解决方案**：禁止直接复制；`create_database_snapshot` 是唯一入口。

**验收标准**：测试 B2——写入后不 checkpoint，立即备份，快照能独立打开且数据完整。

---

## 10. 备份期间如何阻止 GC 误删对象？

**结论**：`app_settings` 里的 `backup.running` 标记，GC 检测到就跳过本轮。

**技术依据**：对象不可变 → 备份期间只需阻止删除，不需阻止写入。

**风险**：如果 GC 已经在跑（正在删），备份才开始——两边都会看到对方"没有标记"。

**解决方案**：双向下锁——
- GC 开始前检查 `backup.running`
- 备份开始前检查是否有 `storage_operations` 的 `pending` GC

**验收标准**：测试 B13——备份时触发 GC，GC 跳过并记录原因。

**残留风险**：如果两个进程同时开始（检查都通过），仍可能冲突。缓解：把这两个检查放在同一个事务里（`BEGIN IMMEDIATE`）。

---

## 11. 模型升级如何不影响现有任务？

**结论**：多版本共存 + 使用租约。

**技术依据**：
- `models.rs:214` 的 `.versions/<id>/<version>` 已支持并存
- `model_usage_refs` 记录谁在用

**风险**：任务启动时读的是"当前激活版本"，如果中途激活切换了，任务可能用到另一个版本。

**解决方案**：**任务启动时把 `(model_id, revision)` 写进 `stage_attempts`**，之后只用那个版本，不看 `.active`。

**验收标准**：任务运行中切换激活版本，任务仍用原版本完成，结果里记录的是原版本。

---

## 12. 旧 JSON 如何逐步退出？

**结论**：五阶段（Expand → Migrate → Validate → Switch → Contract），前四阶段旧程序都能打开。

**技术依据**：`legacy_json` 列保留原文；特性开关控制读取路径。

**风险**：Switch 阶段某个数据项漏迁，UI 会显示空。

**解决方案**：
- Validate 阶段的双向对照（`legacy-migration-2.1.md` §5）
- Switch 用特性开关，可逐项回退
- 断言"切换后 `legacy_json` 零读取"

**验收标准**：全部切换后，全量搜代码，`legacy_json` 只出现在迁移模块。

---

## 13. 数据库迁移失败如何回滚？

**结论**：分阶段回滚，Contract 之前都可回滚。

**技术依据**：
- 每个 Phase 前有快照（`schema.rs:81-87` 的模式）
- 新数据按 `library_id` / `lesson_id` 可删除
- 旧数据全程不动

**风险**：Phase 6（文件重排）如果只做了一半，文件在两处都可能。

**解决方案**：复制 → 校验 → 删源。任何时刻中断，源文件都完好。

**验收标准**：测试 F7——在每个 Phase 边界 kill，重启后能续做且无重复。

---

## 14. 旧版本程序如何避免错误打开新数据库？

**结论**：`user_version` 未来版本拒绝（`schema.rs:78` 现有行为）。

**技术依据**：SQLite 的 `user_version` 是唯一的版本判断依据。

**风险**：用户回退版本会看到"此课堂库的版本为 5"，可能恐慌。

**解决方案**：
- 错误信息里说明"请升级应用或从备份恢复"
- 发布说明显著提示"升级后不能回退"

**验收标准**：测试 D5。

**这是 Q16，需要负责人确认。**

---

## 15. Windows 安装升级如何保证用户数据安全？

**结论**：安装目录与数据目录**物理分离**；升级只替换安装目录。

**技术依据**：
- 数据在 `%LOCALAPPDATA%\AI Classroom`（AppData，安装包不碰）
- Library 在用户选定位置
- 安装程序只写 `%LOCALAPPDATA%\Programs\AI Classroom Companion`

**风险**：如果用户把 Library 放在了安装目录下（虽然契约禁止，但没有技术阻止）。

**解决方案**：
- 创建 Library 时校验：不能是安装目录的子目录
- 升级前检测：如果 Library 在安装目录下，警告并拒绝升级

**验收标准**：升级安装后，课堂数量、笔记数、备份列表、模型状态全部不变。

---

## 16. 审查发现的三处内部冲突

这一节是本审查最重要的部分。

### 冲突 1：备份范围与数据库位置矛盾 ⚠️ **必须在 PR A 前解决**

**[决策 2]** 要求备份"完整课堂数据和全部历史"。
**[Q1 建议]** 数据库在 `%LOCALAPPDATA%`，不在 Library 内。
**[现有 `backup_library`]** 备份的是 Library 目录（`db + assets + derived`）。

三者的矛盾：

```
如果数据库在 AppData：
  备份一个 Library 时，数据库不在这个目录里
  → 要么单独备份数据库（但它含所有 Library 的记录）
  → 要么做"部分导出"（只导出这个 Library 的行）

如果是后者：
  backup-recovery-2.1.md 里说的"数据库一致性快照"
  就不是 create_database_snapshot 直接产出，而是"导出子集"
```

**这会让 `backup-recovery-2.1.md` §2.3 的第 ② 步失效**。

三种解法：

| 解法 | 说明 | 代价 |
|---|---|---|
| **A** | 备份 = 全局库 + 指定 Library 的对象 | 恢复时要"只导入这个 Library 的行" |
| B | 每个 Library 有独立的小数据库 | 违反决策 1（单库） |
| C | 备份整个应用（所有 Library） | 实际不可行（跨盘） |

**建议 A**，但需要：
1. `create_database_snapshot` 产出全局快照
2. 备份时额外生成一份"子集 SQL"（`SELECT ... WHERE library_id = ?` 导出）
3. `backup-recovery-2.1.md` §2.3 需要修订

**这条未解决前，PR A 建表可以照常（表结构不受影响），但 PR E 不能开始。**

### 冲突 2：人工笔记的 UI 缺口

§8 指出：`note_revisions` 有 `origin` 区分，但 `storage-ui-ux-2.1.md` 完全没提"用户如何看到自己的人工修改"。

**影响**：PR H（切换读取路径）之后，如果 UI 不显示 revision 切换，用户会以为自己的修改丢了。

**需要补充**：`storage-ui-ux-2.1.md` 应增加一节「笔记版本切换」。

### 冲突 3：`runtimes/` 的位置与统计口径

- `storage-directory-contract-2.1.md` 把 `runtimes/` 放在 `<AppData>\models\runtimes\`
- `global-model-store-2.1.md` 说 `runtimes/` 与模型权重"分离"
- `storage-ui-ux-2.1.md` 的总览把 Python 5.5 GB 算进"模型"

"分离"和"统计在一起"不矛盾，但**文档表述不一致**，容易让实现者困惑。

**修订**：统一说法为"物理上在 `models/runtimes/`，逻辑上独立管理，统计时单列"。

---

## 17. 修订清单

| # | 冲突 | 需修订的文档 | 优先级 | 状态 |
|---|---|---|---|---|
| 1 | 备份范围 vs 数据库位置 | `backup-recovery-2.1.md` §2.3 已改为快照 + 子集导出 | **高** | ✅ **已解（Q23=A）** |
| 2 | 人工笔记 UI 缺口 | `storage-ui-ux-2.1.md` 增加 §11 | 中 | ✅ **已补** |
| 3 | runtimes 表述 | `global-model-store-2.1.md` §2 | 低 | ✅ **已统一** |

**三处冲突全部解决**：冲突 1 依 Q23=A 改为「全局快照 + 子集导出」，冲突 2、3 同日修补。

---

## 18. 完成度自评

任务书第十六节的十六项完成标准：

| # | 标准 | 状态 |
|---|---|---|
| 1 | 已审查当前仓库实际代码 | ✅ 12 个模块，附行号 |
| 2 | 已确认当前数据结构和历史兼容问题 | ✅ 4 节课 / 260 笔记 / JSON 全结构 |
| 3 | 已冻结 ADR | ⚠️ 草案，待你确认 |
| 4 | 已完成全局 SQLite Schema | ✅ 28 张表 |
| 5 | 已完成 ER Diagram | ✅ Mermaid |
| 6 | 已完成 SQL 草案 | ✅ 已实测建库 |
| 7 | 已完成目录契约 | ✅ 13 条路径 |
| 8 | 已完成 Object Store 设计 | ✅ 含崩溃矩阵 |
| 9 | 已完成 Model Store 设计 | ✅ 含五态状态机 |
| 10 | 已完成 Backup & Recovery 设计 | ⚠️ 有冲突 1 待解 |
| 11 | 已完成旧数据迁移路线 | ✅ 12 个 Phase |
| 12 | 已完成 UI/UX 规划 | ⚠️ 有冲突 2 待补 |
| 13 | 已完成 PR 依赖图 | ✅ 10 个 PR |
| 14 | 已完成测试和验收计划 | ✅ 含故障注入 |
| 15 | 已完成架构一致性审查 | ✅ 本文档 |
| 16 | 所有未决问题均已明确标记 | ✅ 25 项（P0 全定、P1 5 项、P2 17 项） |

**三项⚠️都不是遗漏，是等你决策或需要补写。**
