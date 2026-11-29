# Storage Implementation Roadmap 2.1

- **状态**：规划
- **上游**：全部设计文档
- **基线**：`main@9127e5a`

---

## 1. GitHub Issue 实况（先纠正编号）

**[事实]** 查到的实际状态（2026-11-29）：

```
#12 [OPEN]    feat(models): separate model assets from the lesson library
              and track their lifecycle
#13 [MERGED]  feat: worker heartbeats, zero-cost resend, and a modular desktop
#11 [MERGED]  feat(storage): record cloud attempts so a timed-out request is not paid twice
#10 [MERGED]  docs: durable cloud attempts design and the release gate checklist
#1..#9        （均已合并）
#14           不存在
```

**与任务书编号的差异**：

| 任务书说法 | 实际 |
|---|---|
| #12 Global Database | #12 是**模型分离**，不是数据库 |
| #13 Object Store | #13 是**已合并的 PR**，号已占用 |
| #14 Backup & DR | 不存在 |

**处理**：

- **#12 复用**——它正好对应决策 3（全局 Model Store），不需要新建
- **#13 不可用**——GitHub 的 Issue 与 PR 共享编号空间，已被占用
- **建议新建 Issue 从 #14 起**，本文档用「建议 Issue」列标注，**不代为创建**

## 2. PR 总览

十个 PR，分四个阶段。

| PR | 标题 | 建议 Issue | 依赖 | 可并行 |
|---|---|---|---|---|
| **A** | `feat(storage): schema 2.1 tables and pragma baseline` | 新建（Global Database） | — | — |
| **B** | `feat(storage): link imports and content-addressed objects` | 新建（Object Store） | A | 与 D 并行 |
| **C** | `feat(storage): dedupe existing objects and expose reclaim` | 新建（Object Store） | B | 与 D 并行 |
| **D** | `feat(models): move the model store out of the library` | **#12** | A | 与 B/C 并行 |
| **E** | `feat(backup): manifest, object inventory and restore report` | 新建（Backup & DR） | A, C | — |
| **F** | `feat(migration): phases 1-6 with checkpoints` | 新建（Legacy Migration） | A, B | — |
| **G** | `feat(migration): notes, transcript and workflow phases` | 同上 | F | — |
| **H** | `feat(migration): switch read paths behind a feature flag` | 同上 | G, E | — |
| **I** | `feat(storage): storage center` | 新建（Storage UI） | A, C | 与 E–H 并行 |
| **J** | `feat(storage): gc dry-run and optional archiving` | 新建（GC） | C, H | — |

### 依赖图

```
                    ┌──────────────────────────────────────┐
                    │  A  schema 2.1 + pragma baseline     │
                    └───────────────┬──────────────────────┘
                                    │
        ┌───────────────────────────┼───────────────────────────┐
        ▼                           ▼                           ▼
┌───────────────┐         ┌─────────────────┐         ┌─────────────────┐
│ B  link + CAS │         │ C  dedupe       │         │ D  model store  │
└───────┬───────┘         └────────┬────────┘         │    (#12)        │
        │      B → C               │                  └─────────────────┘
        └──────────►───────────────┤                    独立，可并行
                                    │
                    ┌───────────────┼───────────────┐
                    ▼               ▼               ▼
            ┌──────────────┐ ┌─────────────┐ ┌──────────────┐
            │ F  mig 1-6   │ │ E  backup   │ │ I  storage UI│
            └──────┬───────┘ └──────┬──────┘ └──────────────┘
                   ▼                │          可并行
            ┌──────────────┐        │
            │ G  mig 7-9   │        │
            └──────┬───────┘        │
                   ▼                │
            ┌──────────────┐◄───────┘
            │ H  switch    │
            └──────┬───────┘
                   ▼
            ┌──────────────┐
            │ J  GC/archive│
            └──────────────┘
```

**关键路径**：A → B → C → F → G → H → J

**可并行**：D 与 B/C；I 与 E–H。

## 3. 各 PR 的完整定义

### PR A — Schema 2.1 表与 pragma 基线

| 项 | 内容 |
|---|---|
| **目标** | 建立新表结构，旧表不动；补齐 SQLite 运行时参数 |
| **修改范围** | `crates/storage/src/schema.rs`、新增 `crates/storage/src/schema_v5.rs` |
| **不包含** | 任何数据迁移；任何读取路径切换；UI |
| **DB 变化** | 新增 28 张表；`user_version` 4 → 5 |
| **迁移变化** | 仅建表（Expand），不填数据 |
| **测试** | D1、D5、D6、D7、D8、D9、D10、D11 |
| **验收** | ① 旧库升级后旧表可读<br>② `foreign_keys = 1`<br>③ `busy_timeout = 5000`<br>④ `synchronous = NORMAL`<br>⑤ 现有 104 项 Rust 测试全过 |
| **回滚** | `user_version` 改回 4 + DROP 新表（旧数据未动，安全） |
| **风险** | **`user_version` 跳到 5 后旧程序拒绝打开**（`schema.rs:78` 现有行为）。需要在发布说明里写清 |

**这是唯一一个"改了版本号但没迁移数据"的 PR**。它必须单独发布，让用户的库在升级应用前先完成结构升级。

### PR B — 硬链接导入与内容寻址

| 项 | 内容 |
|---|---|
| **目标** | `Sources::Link`；写入目标改为 `objects/sha256/xx/hash` |
| **修改范围** | `crates/storage/src/source.rs` |
| **不包含** | 已有对象的搬迁（那是 PR C） |
| **DB 变化** | 无（表已在 A 建好） |
| **迁移变化** | 无 |
| **文件清单** | `source.rs`（改造 `import_files`）；`lib.rs`（导出 `Sources::Link`）；测试 |
| **测试** | O1、O2、O4、O5、O6、O10、O11、O16 |
| **验收** | ① 同卷导入后磁盘增长 < 1 MB<br>② 跨卷自动复制<br>③ hash 与旧实现一致<br>④ 旧 `assets/` 路径仍能读（兼容） |
| **回滚** | 特性开关 `storage.import = 'legacy' \| 'cas'` |
| **风险** | 硬链接后用户改原文件会改库内副本。必须同时上线 hash 校验（`verify_external_source` 扩展） |

### PR C — 去重既有对象

| 项 | 内容 |
|---|---|
| **目标** | 把现有 `assets/` 按内容重组，回收重复（实测 175 MB） |
| **修改范围** | 新增 `crates/storage/src/dedup.rs` + CLI 命令 |
| **不包含** | 自动执行；必须用户显式触发 |
| **DB 变化** | 填充 `objects` / `object_locations` / `asset_versions` |
| **迁移变化** | 这实际上是 Phase 6 的前置 |
| **测试** | O1、O3、O12、O13、O14、O17 |
| **验收** | ① 13 个文件 → 11 个对象<br>② 总大小 514 MB → 339 MB<br>③ 每份对象 hash 可复算<br>④ 所有课堂仍能打开 |
| **回滚** | 备份目录还在（原文件不删直到校验通过） |
| **风险** | **中等**。这是唯一会动已有文件的 PR。必须先复制、校验、再删 |

### PR D — 模型移出课堂库（#12）

| 项 | 内容 |
|---|---|
| **目标** | `models/` 从 Library 移到 `%LOCALAPPDATA%\AI Classroom\models` |
| **修改范围** | `apps/desktop/src-tauri/src/models.rs`（改根路径） |
| **不包含** | 状态机、租约（可分后续 PR） |
| **DB 变化** | 填充 `model_catalog` / `model_installations` |
| **测试** | M7、M8、M9 |
| **验收** | ① 换 Library 不触发下载<br>② 库目录不再含 `models/`<br>③ 14.5 GB 校验通过 |
| **回滚** | 移回原位 |
| **风险** | 迁移 14.5 GB 需要空间或时间（Q3）。**建议先做只读探测**：新位置有就用新的，没有就去旧位置找 |

**这是最独立的一个 PR**，只改一个文件，与其他 PR 无交叉。

### PR E — 备份 Manifest 与恢复报告

| 项 | 内容 |
|---|---|
| **目标** | 备份带 Manifest；恢复输出报告 |
| **修改范围** | `crates/storage/src/library_backup.rs`（285 行，扩展） |
| **不包含** | 增量备份；定期复检 |
| **测试** | B1、B2、B3、B4、B5、B6、B7、B10、B11 |
| **验收** | ① Manifest 含 counts/models_required/external_refs<br>② 恢复后报告与 manifest 对照<br>③ 备份期间允许写入（只锁 GC） |
| **回滚** | 旧格式备份仍可恢复 |
| **风险** | 放宽"备份期间禁止写入"需要严格的 GC 互锁，否则会产生残备份 |

### PR F — 迁移 Phase 1–6

| 项 | 内容 |
|---|---|
| **目标** | 盘点、建 Library、迁课程课堂、迁 Asset、迁对象文件 |
| **修改范围** | 新增 `crates/storage/src/migrate/` 模块 |
| **不包含** | Phase 7–12 |
| **测试** | D2、D3、D4 + 真实数据迁移的前半 |
| **验收** | ① 4 节课、11 个 asset 全部就位<br>② 每个 Phase 有检查点<br>③ 中断后可续<br>④ 旧 JSON 仍可读 |
| **回滚** | 按 `library_id` 删新行 |
| **风险** | Phase 6 动文件，**必须复制-校验-再删** |

### PR G — 迁移 Phase 7–9

| 项 | 内容 |
|---|---|
| **目标** | 笔记、转录、说话人、Artifact、Workflow |
| **测试** | 真实数据的 1190 段 speaker / 193 段 ASR / 260 条笔记 |
| **验收** | ① 各表行数与 JSON 逐课相等<br>② `cleanup` 与 `asr` ordinal 对齐<br>③ `PRAGMA foreign_key_check` 空 |
| **回滚** | 按 `lesson_id` 删 |
| **风险** | `cleanup` 数组长度与 `asr` 不等时必须报警，不能静默截断 |

### PR H — 切换读取路径

| 项 | 内容 |
|---|---|
| **目标** | 读新表；用特性开关控制 |
| **修改范围** | `apps/desktop/src/main.tsx` 及其 hooks |
| **测试** | 现有 18 个 E2E 全过 + 新增读取对比测试 |
| **验收** | ① 开关打开后 UI 与开关关闭时一致<br>② `legacy_json` 零读取（计数断言） |
| **回滚** | 关开关 |
| **风险** | **最高**。所有读取路径同时改动，E2E 覆盖不足的地方会漏 |

**建议再拆两个**：H1 只读（列表、笔记），H2 写（保存人工笔记）。

### PR I — Storage Center

| 项 | 内容 |
|---|---|
| **目标** | 8 个界面 |
| **修改范围** | `apps/desktop/src/Storage*.tsx` |
| **不包含** | 后端逻辑 |
| **测试** | 视觉验收 + 键盘可达 |
| **验收** | 与 `storage-ui-ux-2.1.md` 一致 |
| **风险** | 低（纯前端） |

### PR J — GC 与归档

| 项 | 内容 |
|---|---|
| **目标** | Dry Run → 候选 → 执行；可选 Opus 归档 |
| **不包含** | 默认启用 |
| **测试** | O12、O13、O14 + M10 |
| **验收** | ① 默认关闭<br>② Dry Run 不删任何东西<br>③ 执行需二次确认 |
| **风险** | 删除不可逆。**必须独立 PR、独立开关、独立确认** |

## 4. 顺序约束

**必须顺序**：

```
A → B → C      （A 建表，B 用表，C 填表）
F → G → H      （迁移三阶段）
H → J          （没切换就不能 GC，否则会删掉还被 JSON 引用的对象）
```

**可以并行**：

| 并行组 | 说明 |
|---|---|
| B/C 与 D | D 只改一个文件，与对象存储无交叉 |
| I 与 E/F/G/H | UI 只读接口，可在后端就绪前先做 |
| E 与 F/G | 备份可以先用旧结构做，只是 Manifest 内容不同 |

**不能在 I 之前发布 J**：GC 界面必须有。

## 5. 禁止的组合

| 不要 | 原因 |
|---|---|
| A 与 F 合成一个 PR | A 只需几小时，F 需要几天；合并会让 A 的快速验证失去意义 |
| H 与 J 合成 | 切换未验证就开 GC，是最危险的组合 |
| E 与 F 合成 | 备份是兜底，必须比迁移先就绪 |

## 6. 每个 PR 的共同要求

| 项 | 要求 |
|---|---|
| 测试 | 有对应的 D/O/B/M 编号用例 |
| 回滚 | 必须写清怎么退回去 |
| 文档 | 改动对应的设计文档章节 |
| 升级说明 | 用户可见的行为变化要写进 CHANGELOG |
| 数据安全 | 任何涉及删除的，必须幂等 + 可恢复 |

## 7. 建议的第一个 PR

**PR A（Schema 2.1 表与 pragma 基线）**。

理由：

1. **风险最低**——只加表不填数据，旧数据完全不动
2. **可以立刻验证**——建表后跑 `PRAGMA integrity_check` 与现有测试
3. **解锁其他所有 PR**——B/C/D/E 都需要表先存在
4. **能马上暴露一个问题**——`user_version` 跳 5 后旧程序拒绝打开，这个决定要在此时确认（Q16）

**不建议先做 C（去重）**：虽然有 175 MB 的立竿见影效果，但它会动用户文件，而且没有新表支撑（`objects` 表还没建）。

## 8. 尚不能开始编码的原因

任务书要求"当前不能直接开始编码的原因（如有）"。列出三条：

**① 有 3 个影响形态的未决项**

```
Q1  数据库位置      → 影响 libraries 表结构与目录契约
Q2  外部引用入备份  → 影响 Manifest 结构与备份大小
Q5  Object 隔离粒度 → 影响 object_locations 语义
```

这三项不定，PR A 建表时就可能建错。

**② PR A 有一个用户可见的破坏性变化**

`user_version = 5` 后旧程序无法打开库。这个决定需要负责人明确确认（Q16），否则用户回退版本时会看到"此课堂库的版本为 5"。

**③ Contract 的时机未定（Q4）**

不影响前 11 个 PR，但影响"什么时候能删旧 JSON"。

**其余工作可以开始**：Q1/Q2/Q5 可以先用建议默认值推进（文档已标注草案），不阻碍 PR A 的实现——只要在正式合并前确认。

## 9. 未决

| # | 问题 | 阻塞 |
|---|---|---|
| Q1 | 数据库位置 | PR A |
| Q2 | 外部引用入备份 | PR E |
| Q5 | Object 隔离 | PR A、B |
| Q16 | `user_version` 跳 5 的兼容性告知 | PR A |
| Q22 | 是否新建 Issue #14 起 | 流程 |
