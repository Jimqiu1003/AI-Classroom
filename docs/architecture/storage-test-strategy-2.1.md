# Storage Test Strategy 2.1

- **状态**：规划
- **上游**：[`storage-architecture-2.1.md`](./storage-architecture-2.1.md)
- **基线**：现有 Rust 104 项、Python 30 项、E2E 18 场景

---

## 1. 立场

存储层的 bug 和 UI 层的 bug 性质不同：**UI 出错用户能看见，存储出错用户看不见**。

所以这个测试套件的重点不是覆盖率，是**三个具体问题**：

1. 崩溃之后，数据还在吗？
2. 迁移之后，数量对得上吗？
3. 备份拿出来，能独立打开吗？

**不追求**：所有函数的单元测试。`object_locations` 的 CRUD 不需要 20 个用例。

## 2. 测试金字塔

```
        ┌─────────────────────┐
        │  真实数据迁移（1）    │  拿真库的脱敏副本跑完整迁移
        ├─────────────────────┤
        │  故障注入（12）      │  杀进程、盘满、文件锁、提交失败
        ├─────────────────────┤
        │  集成（约 40）       │  跨模块：导入→处理→备份→恢复
        ├─────────────────────┤
        │  契约（约 30）       │  Schema 约束、hash、路径规则
        └─────────────────────┘
```

**没有纯单元测试层**，因为存储逻辑的正确性都在交互处（文件 + 数据库 + 时间），单测只能测到无意义的部分。

## 3. 数据库测试

| # | 用例 | 方法 | 通过标准 |
|---|---|---|---|
| D1 | 全新库建表 | 空目录 → 初始化 | 28 张表，`user_version = 5` |
| D2 | v4 → 5 迁移 | 复制真实 v4 库 | 迁移后行数一致，`integrity_check = ok` |
| D3 | 迁移中断 | 迁移中 kill 进程 | 重启后从断点继续，无重复行 |
| D4 | 迁移重复执行 | 连跑两次迁移 | 第二次直接返回，无副作用 |
| D5 | 高版本拒绝 | 把 `user_version` 改成 99 | 报错"请用支持它的应用打开" |
| D6 | 外键开启 | 插入非法引用 | `FOREIGN KEY constraint failed` |
| D7 | 外键级联 | 删 library | 其 courses/lessons/assets 全部级联删除 |
| D8 | RESTRICT 保护 | 删仍被引用的 object | 拒绝 |
| D9 | CHECK 约束 | `end_ms < start_ms` | 拒绝 |
| D10 | UNIQUE 约束 | 同库同名课程 | 拒绝 |
| D11 | 完整性检查 | 手工破坏页 | `integrity_check` 报出 |
| D12 | WAL 恢复 | 写入后 kill，不 checkpoint | 重开后数据在 |
| D13 | 并发读 | 4 线程同时 SELECT | 全部成功，无 `SQLITE_BUSY` |
| D14 | 并发写 | 2 线程同时 INSERT | 串行完成，无丢失（`busy_timeout` 生效） |
| D15 | 长事务阻塞 | 一个连接持锁 5s | 另一个在 5s 内等到，不是立即失败 |
| D16 | 十万行查询 | 造 10 万 segment | `(revision_id, start_ms)` 索引命中，< 50ms |

**D12 和 D14 是重点**。前者验证 WAL 真的在工作，后者验证 `busy_timeout` 真的在等。

### 3.1 D2 的具体做法

```powershell
# 将变量指向本机的旧版测试课堂库，再复制数据库
$libraryRoot = (Resolve-Path -LiteralPath '<旧版测试课堂库>').Path
Copy-Item -LiteralPath (Join-Path $libraryRoot 'database/classroom.db') -Destination (Join-Path $env:TEMP 'v4-test.db')
# 跑迁移
.\target\release\classroom-cli.exe migrate --db $env:TEMP\v4-test.db
# 对照
.\target\release\classroom-cli.exe verify --db $env:TEMP\v4-test.db --against $env:TEMP\v4-test.db.pre
```

**必须有 CLI**。存储测试不能依赖 GUI。

## 4. Object Store 测试

| # | 用例 | 方法 | 通过标准 |
|---|---|---|---|
| O1 | 内容去重 | 同一文件导入两次 | `objects` 1 行，`assets` 2 行 |
| O2 | 去重不丢版本 | 同一 asset 换文件 | `asset_versions` 2 行，两个对象都在 |
| O3 | hash 校验 | 手工改对象一个字节 | 检测到 `corrupt` |
| O4 | 重复导入不同名 | 同内容不同文件名 | 仍只有 1 个对象 |
| O5 | 并发导入 | 两线程同时导入同一文件 | 只发布一次，无损坏 |
| O6 | 发布中断 | 写 staging 时 kill | `.partial` 残留，启动时清理 |
| O7 | 半写文件 | staging 写一半断电（模拟） | 正式路径无半成品 |
| O8 | 磁盘满 | 用 VHD 造小盘 | 报错说明差额，staging 清理 |
| O9 | 文件锁 | 用另一个句柄独占源文件 | 退避重试后成功或明确报错 |
| O10 | 硬链接 | 导入后删原文件 | 库内对象仍可读 |
| O11 | 跨卷回退 | 源 C: 目标 D: | 自动复制，`storage = "copied"` |
| O12 | GC 保护 | 对象被备份引用 | 不在候选 |
| O13 | GC 保护 | 对象被旧 asset_version 引用 | 不在候选 |
| O14 | GC Dry Run | 造孤儿对象 | 出现在报告，未删除 |
| O15 | 孤儿反向 | 删对象文件 | 打开课堂报 `missing` |
| O16 | 路径过长 | 240+ 字符 | 发布前报错 |
| O17 | 相对路径 | Library 移到新位置 | 对象仍能定位 |

### 4.1 O5 的并发验证

两个进程同时导入同一份 89 MB 文件：

```rust
// 期望：只有一个 .partial，只有一个发布
// 实现要点：create_new(true) 保证只有一个进程能创建 staging
//          另一个拿到 AlreadyExists，等待后走"已存在"分支
```

**不能只靠单进程多线程测**——`create_new` 的原子性要在跨进程下验证。

## 5. Backup 测试

| # | 用例 | 方法 | 通过标准 |
|---|---|---|---|
| B1 | 快照一致性 | 备份时并发写新课堂 | 备份内无新课堂，引用全可解析 |
| B2 | WAL 一致性 | 备份时有未 checkpoint 数据 | 快照可独立打开 |
| B3 | 备份中断 | 复制到 50% kill | 标 `building`，不被当有效备份 |
| B4 | 对象损坏 | 改备份里一个字节 | 恢复时检测，指出文件 |
| B5 | 对象缺失 | 删备份里一个对象 | 恢复时报"缺 N 个" |
| B6 | Manifest 缺失 | 删 manifest.json | 恢复时明确报错 |
| B7 | 数量不符 | 改 manifest 的 counts | 恢复时对照失败 |
| B8 | 恢复到新路径 | 备份 → 新目录 | 全部可读 |
| B9 | 跨机器 | 备份拷到另一台 | 相对路径全部有效 |
| B10 | 模型缺失 | 恢复到无模型机器 | 列出缺失清单 |
| B11 | 外部引用 | 含 external 的备份 | manifest 标 `included: false` |
| B12 | 旧版本备份 | 用 2.0 备份恢复到 2.1 | 走迁移流程 |
| B13 | GC 互锁 | 备份时触发 GC | GC 跳过 |
| B14 | 保留策略 | 造 10 个备份 | 只留 N 个 + 迁移前永久 |
| B15 | 定期复检 | 手工损坏旧备份 | 复检发现并标 `corrupt` |

### 5.1 B1 的具体做法

```rust
// 线程 A：backup_library(...)
// 线程 B：循环导入新课堂
// 断言：备份的 manifest.counts.lessons == 备份开始时的数量
//      备份里每个 object 的 sha256 都能在备份目录找到
```

**这是整个套件里最重要的一条**。它验证"允许写入的备份"真的成立。

## 6. Model Store 测试

| # | 用例 | 方法 | 通过标准 |
|---|---|---|---|
| M1 | 下载中断 | 下到 50% kill | 重启续传，不重头 |
| M2 | hash 不匹配 | 改下载内容 | `failed`，指出文件 |
| M3 | 状态机跳步 | installed → ready | 拒绝 |
| M4 | 激活失败回退 | 装损坏模型并激活 | 自动退回旧版本 |
| M5 | 使用中卸载 | 任务运行中卸载 | 拒绝，提示占用数 |
| M6 | 租约泄漏 | kill 任务进程 | 重启后清理租约，可卸载 |
| M7 | 多版本共存 | 装 v1 再装 v2 | 两目录都在 |
| M8 | 跨库共享 | 建第二个 Library | 不触发下载 |
| M9 | 自定义根 | 改位置 | 迁移后可用 |
| M10 | 完整性校验 | 改一个模型文件 | `failed`，准确定位 |

### 6.1 M1 的续传验证

```
下 50% → kill → 记录 .partial 大小
重启 → 观察 .partial 继续增长，不是归零
```

**断言 partial 的字节数单调递增**，而不是只断言"最终成功"——后者无法区分"续传"和"重下"。

## 7. 真实数据迁移测试

任务书要求"使用脱敏的 RC1/RC2 真实结构样本，不能只使用空数据库测试"。

### 7.1 样本来源

**[事实]** 当前库：4 节课、260 条笔记、11 个 asset、193 段 ASR、1190 段 speaker。

脱敏方式：

| 字段 | 处理 |
|---|---|
| `title` | 换成 `Lesson A/B/C/D` |
| `course` | 换成 `Course 1/2` |
| `notes[].text` | 保留**结构**，文本替换成等长占位（`知识点的文字内容`） |
| `asr[].text` | 同上 |
| 音频文件 | 换成同长度的静音（保持大小，测性能） |
| 图片 | 换成纯色 JPG（保持尺寸） |

**必须保留的**：所有数组长度、所有字段名、所有时间戳格式、所有 id 的形态。

### 7.2 迁移断言

```sql
-- 课堂数
SELECT count(*) FROM lessons;                          -- 4
-- 笔记总数
SELECT count(*) FROM notes;                            -- 260
-- 最大的课
SELECT count(*) FROM speaker_segments WHERE ...;       -- 1190
SELECT count(*) FROM transcript_segments WHERE ...;    -- 193
-- cleanup 对齐
SELECT count(*) FROM transcript_segments
 WHERE revision_id = ? AND clean_text IS NOT NULL;     -- 193
-- 外键
PRAGMA foreign_key_check;                              -- 空
-- 完整性
PRAGMA integrity_check;                                -- ok
```

**每一条都写死在测试里**，不是"看日志感觉对"。

### 7.3 迁移性能

| 数据量 | 目标耗时 |
|---|---|
| 4 节课（当前） | < 30s |
| 50 节课 | < 5min |
| 200 节课 | < 20min |

超过就要考虑分批 + 进度反馈。

## 8. 故障注入

任务书列出八种，逐个给方法。

| # | 注入 | Windows 方法 | 验证点 |
|---|---|---|---|
| F1 | 强制结束进程 | `Stop-Process -Force` 在指定时刻 | 重启后数据一致 |
| F2 | 磁盘空间不足 | `mountvol` + VHD，或 `fsutil file createnew` 填满 | 报错清晰，无半成品 |
| F3 | 文件锁定 | `[IO.File]::Open($p,'Open','Read','None')` | 退避重试或明确失败 |
| F4 | 数据库提交失败 | 库文件设只读 | 事务回滚，文件不发布 |
| F5 | Staging 损坏 | 随机改 `.partial` 字节 | 校验失败，不发布 |
| F6 | 模型下载中断 | kill 在 50% | 续传 |
| F7 | 迁移中断 | 在每个 Phase 边界 kill | 续做不重复 |
| F8 | 备份中断 | 复制中途 kill | 标 `building` |

### 8.1 F1 的注入点

`Stop-Process` 需要精确时机。做法：在代码里加**测试专用注入点**（`#[cfg(test)]` 下的 `tokio::time::sleep` 或环境变量控制的 `panic!`）：

```rust
if std::env::var("CLASSROOM_TEST_CRASH_AT").as_deref() == Ok("after_publish") {
    std::process::exit(1);   // 模拟崩溃，不做清理
}
```

**这不是产品代码的可疑分支**——它由环境变量控制，发布版本里行为不变。

注入点清单：

```
after_staging_write      staging 写完，未算 hash
after_hash               hash 算完，未发布
after_publish            文件已发布，未落库
after_db_commit          库已提交，op 未标完成
mid_backup_objects       备份复制到一半
mid_migration_phase7     迁移第 7 阶段中途
```

### 8.2 F2 的具体做法

```powershell
# 造一个 500MB 的 VHD 并挂载
$vhd = "$env:TEMP\small.vhdx"
New-VHD -Path $vhd -SizeBytes 500MB -Dynamic
Mount-VHD -Path $vhd
# 把 Library 指到挂载点，导入一个 600MB 文件
```

**验证**：报错必须包含"需要 X，可用 Y"，不能只说"写入失败"。

### 8.3 每个注入点的验收

| 注入点 | 必须满足 |
|---|---|
| 任一 | 重启后 `PRAGMA integrity_check` 为 ok |
| 任一 | 没有"库里有记录但文件不存在"且未标记 |
| 任一 | 没有"文件存在但库里无记录"且未被识别为孤儿 |
| 任一 | 用户能看到发生了什么 |

## 9. 回归护栏

每次存储相关 PR 必须跑：

```
①  cargo test -p classroom-storage          （现有 104 项）
②  cargo test -p classroom-companion        （src-tauri）
③  node tests/e2e/desktop.mjs               （18 场景，45s）
④  storage-suite 的全部契约与集成测试        （新增，目标 < 3min）
⑤  真实数据迁移（用脱敏样本）               （新增，目标 < 30s）
```

**④⑤ 只在 CI 跑**，本地用 `--fast` 跳过耗时的故障注入。

## 10. CI 配置建议

```yaml
storage-tests:
  runs-on: windows-2022        # 与 E2E 一致，不用 windows-latest
  steps:
    - cargo test -p classroom-storage
    - cargo test -p classroom-companion
    - storage-suite --exclude fault-injection
    - storage-suite --only fault-injection   # 单独 job，允许重试
```

**故障注入单独 job**：它会杀进程、占满盘，与常规测试混跑会互相干扰。

## 11. 不做的测试

| 不做 | 理由 |
|---|---|
| 每个 SQL 语句的单测 | 约束由 `schema-2.1.sql` 保证，测 28 张表各一遍是浪费 |
| 100% 覆盖率 | 存储代码的覆盖率与正确性相关性低 |
| 压力测试（百万行） | 当前规模是十万行级，压到百万没有决策价值 |
| 性能基准的 CI 门禁 | 机器差异大，容易假阳性；只在本地跑 |

## 12. 未决

| # | 问题 | 影响 |
|---|---|---|
| Q19 | 是否引入 `storage-suite` 独立测试 crate | 组织方式 |
| Q20 | 故障注入的默认执行策略（本地是否默认跳过） | 开发体验 |
| Q21 | 脱敏样本是否入库（含静音音频约 500MB） | 仓库体积 |
