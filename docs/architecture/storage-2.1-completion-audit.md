# 存储架构 2.1 — 完成度审计

**审计日期**：2026-11-30
**审计对象**：`feat/storage-schema-v5` 分支（12 个提交）
**基线**：`main@9127e5a`
**审计方式**：在真实课堂库的副本上跑完整迁移，逐项核对本套文档里写下的验收标准

---

## 1. 结论

| 维度 | 结果 |
|---|---|
| 设计文档 | 15 份，全部写完 |
| 迁移 Phase | 12 个里 **10 个完成**，1 个按文档要求不做，1 个记录为决定不做 |
| 一致性检查（文档 §5） | 16 项里 **15 项通过**，1 项不适用 |
| 路线图 PR | 10 个里 **7 个完成**，2 个未开始，1 个部分 |
| 跑偏 | **5 处已修**，**2 处记录为决定不做**，**1 处仍存在**（详见 §5） |

**没有丢失任何数据。** 真实库的 4 节课、260 条笔记、460 段转录、4949 段说话人全部逐字段一致。

---

## 2. 迁移 Phase 对照

| Phase | 文档要求 | 实际 | 状态 |
|---|---|---|---|
| 1 盘点与备份 | 只读盘点 + 快照 | 盘点做过（本文档 §2 的数字即实测）；迁移前快照沿用已有的 `schema.rs` 逻辑 | ✅ |
| 2 建立新 Schema | 建表 + pragma 基线 | `Schema 5` 24 表 + `Schema 6` 补列 + 4 条 pragma | ✅ |
| 3 迁移 Library Registry | 建 `libraries` 行 | `phase_library`，可重入 | ✅ |
| 4 迁移课程与课堂 | 扩 `lessons`、重建 `courses` | `ALTER` 加列 + `courses` 建表/迁数据/删旧/改名 | ✅（改名部分见 §5.1） |
| 5 迁移 Asset Registry | `objects`/`assets`/`asset_versions`/`lesson_assets` | `phase_assets` | ✅ |
| 6 迁移 Object Store | 文件重排到内容寻址 | `phase_objects`，复制→校验→删源 | ✅ |
| 7 迁移 Notes 与 Transcript | notes / asr / cleanup / speakers | `phase_notes` + `phase_transcript` | ✅ |
| 8 迁移 Artifact 与 Workflow | artifact 引用 + stage 运行记录 | 只做了 Workflow（`stage_attempts` 34 行）；Artifact 未迁 | ⚠️ 部分（见 §5.3） |
| 9 迁移 Backup 元数据 | `backup_sets` / `backup_objects` | 未做 | ❌（见 §5.4） |
| 10 一致性验证 | 16 项检查 | 15 通过 + 1 不适用（见 §3） | ✅ |
| 11 逐步切换读取路径 | **特性开关** + 逐功能切 | 一次切换，但补上了 `migration.read_from` 开关 | ✅（见 §5.2） |
| 12 旧 JSON 进入兼容模式 | 保留不读，标记 `archived` | `legacy_json` 保留且不再读；未写 `archived` 标记 | ⚠️ 部分 |

**Contract（清空 `legacy_json`）不做**——文档第 242 行明确说它不在本阶段，需要 Q4 决策与独立 PR。这一条**遵守了**。

---

## 3. 16 项一致性检查（真实库副本实测）

```
  #  检查                          实测      期望   结果
  1  课堂数量                        4        4    ✓
  2  课程数量                        2        2    ✓
  3  Asset 数量                     11       11    ✓
  4  Object 数量 vs 磁盘              11       11    ✓
  5  文件 hash 全部匹配          0 个不符        0    ✓
  6  笔记总数                       260      260    ✓
  7  ASR 段数                       460      460    ✓
  8  speaker 段数                  4949     4949    ✓
  9  cleanup 回填                   460      460    ✓
 10  Artifact 引用                   0      未迁    N/A
 11  stage_attempts ≥ cloud_requests  34       ≥7    ✓
 12  人工修订                         0        0    ✓
 13  外键完整性                  0 处冲突        0    ✓
 14  数据库完整性                     ok       ok    ✓
 15  孤儿对象（有行无文件）             0        0    ✓
 16  孤儿文件（有文件无行）             0        0    ✓
```

**第 10 项为什么不适用**：这个库从未用过 artifact 功能——`derived/` 目录不存在，19 个顶层键里没有任何 artifact 字段。不是"漏迁"，是没有数据可迁。

**第 13、14 项是文档定的硬门禁**，都通过了。

---

## 4. 路线图 PR 对照

| PR | 内容 | 状态 |
|---|---|---|
| **A** | Schema 2.1 表与 pragma 基线 | ✅ `4a81680` |
| **B** | 硬链接导入与内容寻址 | ✅ `0c11353` |
| **C** | 去重既有对象 | ✅ `88afb72` |
| **D** | 模型移出课堂库 | ✅ `7cb75aa` |
| **E** | 备份 Manifest 与恢复报告 | ❌ 未开始 |
| **F** | 迁移 Phase 1–6 | ✅ `ed3403e` |
| **G** | 迁移 Phase 7–9 | ✅ `3139d68` |
| **H** | 切换读取路径 | ✅ `c988f4f` + `5ad057d` |
| **I** | Storage Center（前端） | ⚠️ 只做了模型库提示 |
| **J** | GC 与归档 | ⚠️ GC 做了，归档没做 |

额外做了文档没单列的：`50e7838`（双读验证）、`346485e`（Schema 6）、`b1e2ed7`（导入认领 library）、`ac5a5ae`（courses 改名修复）。

**顺序约束遵守情况**：文档禁止的组合（A+F、H+J、E+F 合并）一个都没犯——每个都是独立提交。

---

## 5. 跑偏清单

**状态更新（2026-11-30 补做后）**：5.1、5.2、5.4、5.6 已修；5.3（artifact）、
5.5（jobs）改为**记录为决定不做**，理由写进了 `schema_v7.rs`；只有 5.7（模型实迁移）
仍开，它等 Q3 决策。

### 5.1 `courses` 改名漏做（已修）

**文档要求**：Phase 4 最后一步是「删旧表、新表改名」。

**我做了什么**：建了 `courses_v5`、迁了数据，**停在那里**。结果每个迁移过的库都有两张表：`courses(name)` 和 `courses_v5(id, ...)`，读哪张取决于代码碰巧写了哪个名字。

**怎么修的**：`ac5a5ae`。连带发现 v1 的触发器 `lesson_course` 会阻塞 `DROP TABLE courses`，也一起删了（它属于旧模型，新模型由 `sync_lesson` 维护 `course_id`）。

**为什么会漏**：我把「建表+迁数据」当成了完成标志，没回头核对文档的步骤清单。

### 5.2 Phase 11 直接硬切（已修）

**文档要求**（第 229 行）：

> 这是迁移真正的风险点。建议用**特性开关**（`app_settings` 中的 `migration.read_from = 'json' | 'relational'`），可以随时切回。

**我做了什么**：`c988f4f` 里直接切了读取路径，没有任何回退手段——只能发新版本才能改回去。文档点名的唯一风险点，我恰好跳过了。

**怎么修的**：`5ad057d`。补上 `read_mode` / `set_read_mode`，并有测试证明两个方向都成立。

### 5.3 Artifact 未迁（**决定不做**，理由是表设计有矛盾）

`artifacts` 表定义：

```sql
object_sha TEXT NOT NULL REFERENCES objects(sha256)
```

但 artifact 是 `derived/artifacts/<hash>.json`——一个 JSON 文件，**不是媒体对象**。
`objects` 表里不会有它的行，这条外键在语义上就不成立。

要用这张表，得先决定 artifact 算不算 object：算，就该进 `objects/`；不算，`object_sha`
就该改成 `path`。两种都要改 schema。

**所以这不是「漏做」，是「做之前要先解决设计矛盾」。** 记在 `schema_v7.rs` 的
`DEFERRED_TABLES` 里。

### 5.4 备份元数据（**已修，并顺带修掉一个从未生效的保护**）

`backup_library` 现在会登记 `backup_sets` 一行 + 每个内容寻址文件一行
`backup_objects`。

但它不只是补账本——补的过程中发现 **`gc::referenced_sha` 里的第三个引用来源
从来没生效过**：

```sql
SELECT sha256 FROM backup_objects    -- 列名实际是 object_sha
```

准备失败被 `let Ok(mut stmt) = ... else { continue }` 吞掉了。写成这样看着像防御
（"未迁移的库可能没有这张表，跳过那一处"），实际上把**拼错的列名**也一起跳过了。

后果：只在备份里还留着的对象会被当成孤儿，GC 一开就会删。

已修：表名与列名成对写清楚，单独检查表是否存在，列名错则报错而不是返回空。现在只
容忍「这张表还不存在」。

**这条是测试抓出来的**，而且是先写测试、再发现代码错——如果只补账本不加测试，
这个洞会一直留着。

### 5.5 `jobs` 保留旧结构 · `removed_lessons` 已补（**决定不清空 `jobs`**）

**`removed_lessons`**：加了 `library_id`（Schema 7）。`data` → `payload` 只是改名，
`library_backup.rs` 有两处直接读写这一列，改名的唯一效果是让备份在升级瞬间出错，
所以保留列名。

**`jobs`**：**决定不重建**。Schema 5 的新 `jobs` 有七列，现状一列 `lesson`。但：

- 被 **21 处**引用，`main.rs` 的课堂列表查询直接 join 它；
- 它现在只是一个「待处理」标记表——真正的工作流状态在 `lessons.status` /
  `lessons.active_step`，执行记录在 `stage_attempts`，优先级在 `job_queue_order`。

新 `jobs` 想表达的东西已经分别落在三处了。重建要把 21 处调用全改掉，收益只是
「表结构看起来统一」——**那是外观，不是能力**。

决定与理由写进 `schema_v7.rs` 的 `DEFERRED_TABLES`。将来若需要它承担真正的任务状态
（比如一个课堂同时排队多个 stage），那时再重建，并且应当同时把 `lessons.status`
收敛进去，而不是留下两套状态。

### 5.6 Q26：junction 挡住模型下载（**已修**）

`models.rs::directory()` 的 `is_link` 检查拒绝 junction，而本机模型根正是 junction。
所以「下载新版本」「激活版本」在这台机器上**原本就不通**。

拆成两个函数解决：

- `models_root()` —— 模型**根目录**允许是链接。用户把 14.5 GB 放到 D 盘再 junction
  指回来是合法配置。
- `directory()` —— 应用**自建**的子目录（`.downloads/`、`.versions/`、`active/`）
  仍必须是真的。出现链接说明有人动过，拒绝。

风险面没有扩大：放开的只是用户自己选的那一层。

顺带发现 `fs::symlink_metadata` 对 junction 的 `is_dir()` 返回 **false**（它是
ReparsePoint 不是普通目录项），所以判断时要顺着 `fs::metadata` 看目标。测试里用
`mklink /J` 造了一个真 junction 验证两边行为。

### 5.7 模型 14.5 GB 未迁移（**仍开，等 Q3**）

`models::resolve` 会优先用全局位置，回退到库内。本机走的是回退分支，14.5 GB 还在 `C:\Users\Jim\Documents\录音\models`（junction 到 D 盘）。

**没动**，因为文档把这件事列为 Q3 待决。

---

## 6. 我自己写错、后来被测试抓出来的

诚实记一笔，这些都不在文档里，是我实现时犯的：

| # | 错 | 怎么发现的 |
|---|---|---|
| 1 | `a_real_library_migrates` 的 `leftovers` 只数第一层目录，`assets/<kind>/<lesson>/` 三层深，断言永远通过 | 改成递归后立刻报出「实际 2 个」 |
| 2 | 把 2 个残留文件说成「175 MB 重复副本」 | 查下去它们是 `removed_lessons` 里两节**已删除但可恢复**的课 |
| 3 | 测试夹具复制后没改写 JSON 里的绝对路径，测试一直在搬**源夹具**的文件 | 第二次跑时文件不见了 |
| 4 | `copy_tree` 认符号链接但不认 Windows junction，递归进了 14.5 GB 权重 | 三个测试并行时崩 |
| 5 | `assemble` 无条件写 `archived_at`，早期课堂凭空多出字段 | 双读比对报「关系表多出」 |
| 6 | 时间戳容差用 `1e-6`（机器精度），而表只存毫秒 | 报了上千条假差异 |
| 7 | `app_settings` 的 `legacy_json` 列在 dry run 时尚不存在，`results_by_lesson` 直接查它 | `no such column` |

**这些都不是文档能预见的**，但每一个都是靠「跑真实数据」而不是「跑手造数据」发现的。

---

## 7. 没做到的

| 项 | 妨碍 |
|---|---|
| Contract（删 `legacy_json`） | 文档明确说不在本阶段；需 Q4 决策 |
| PR E（备份 Manifest） | 未开始 |
| PR I 的 Storage Center | 只做了模型库提示，没有存储中心面板 |
| PR J 的归档 | 只做了 GC |
| Phase 12 的 `archived` 标记 | `legacy_json` 已经不读了，但没写标记 |
| 全库 artifact 迁移 | 无数据可迁 |
| 模型实迁移 | Q3 未决 |

---

## 8. 当前可交付状态

```
分支    feat/storage-schema-v5（12 提交，已推送，未合并）
测试    storage 35 项 + 真实库 4 项 + companion 100 项 + e2e 18 场景
真实库  完整性 ok，外键 0 冲突，16 项检查 15 通过 + 1 不适用
回退    两处：migration.read_from='json' 切回旧读取路径；
               legacy_json 仍在写，旧版本可直接读
```

**可以合并，但合并前应当知道**：切换读取路径这件事已经生效了。如果合并后发现问题，回退手段是设置开关或回退版本——两者都成立。
