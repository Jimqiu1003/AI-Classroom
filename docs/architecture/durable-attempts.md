# 云端请求未知状态不自动重试（Durable Attempts）

- 状态：设计草案，未实施
- 代码基线：`origin/main` = `729a0e3`
- 写入范围：仅本文档。本文所有"现状"都对应具体文件与行号；所有"目标"都是待实施设计，不是已完成的功能
- 关联文档：[数据契约](../architecture/data-contracts.md)、[云端 Provider 与隐私规则](../product/cloud-providers.md)

## 0. 一句话

把"发一次云端请求"从一次函数调用升级成一条**持久记录**：发出前先落 `pending`，返回后落终态；
一旦无法证明结局，就停在 `unknown`，**只能由用户决定是否再花一次钱**。

## 1. 现状核实

### 1.1 唯一的记录点

`tutor()` 在云端分支里，只有 `call_worker` 成功返回之后才写一行：

- `apps/desktop/src-tauri/src/main.rs:284` — `let reply = call_worker(...)?;`（失败直接 `?` 上抛）
- `apps/desktop/src-tauri/src/main.rs:285-289` — 成功后才 `INSERT INTO cloud_requests(model,usage,text_chars,images)`
- `apps/desktop/src-tauri/src/main.rs:290` — 云端分支返回 `reply["answer"]`
- `apps/desktop/src-tauri/src/main.rs:293` — 整个 `spawn_blocking` 结果再 `.map_err(err)?`

### 1.2 表结构

`crates/storage/src/schema.rs:11-14`：

```sql
CREATE TABLE IF NOT EXISTS cloud_requests(
    sent_at TEXT DEFAULT CURRENT_TIMESTAMP, model TEXT, usage TEXT,
    text_chars INTEGER, images INTEGER
);
```

无主键、无幂等标识、无 attempt 编号、无状态字段、无 provider 列。`sent_at` 的语义实际是"**成功返回后的插入时刻**"，与名字暗示的"发送时刻"不一致。

### 1.3 这张表今天只写不读

全仓库对 `cloud_requests` 的引用只有两处：`apps/desktop/src-tauri/src/main.rs:287`（INSERT）与 `crates/storage/src/schema.rs:11`（DDL）。UI 与存储层都没有读路径（`grep` 结果：`apps/desktop/src/main.tsx` 无匹配）。
**推论**：新增的 `unknown` 状态在 UI 上没有现成落点，§5 必须同时给出读取入口。

### 1.4 数据库迁移的现有写法

- `crates/storage/src/schema.rs:6` — `const SCHEMA_VERSION: u32 = 3;`
- `crates/storage/src/schema.rs:50-54` — 版本分派：`SCHEMA_VERSION` 直接返回；`0..=2` 继续；`newer` 报"请用支持它的应用打开"
- `crates/storage/src/schema.rs:56-62` — 迁移前先建独立快照目录 `schema-{version}-{uuid}`（实现在 `crates/storage/src/backup.rs:15-34`，快照失败即中止，不会写库）
- `crates/storage/src/schema.rs:64-66` — `TransactionBehavior::Immediate` 单事务
- `crates/storage/src/schema.rs:67-75` — 事务内二次读取版本并防并发变更
- `crates/storage/src/schema.rs:76-82` — 按版本递增执行 DDL 批次（`SCHEMA` / `SOURCE_SCHEMA` / `QUEUE_SCHEMA`）
- `crates/storage/src/schema.rs:83-85` — 最后 `PRAGMA user_version` 再 `commit`

即：**"基础表 + 逐版本补丁 + 单事务 + 版本号最后落"** 是必须照抄的风格。

### 1.5 Worker 侧：云端调用点与超时

- `workers/ai/worker.py:480-485` — `tutor` 阶段：本地走 `ollama`，云端走 `cloud_api.complete`
- `workers/ai/worker.py:481` — prompt 在 **Python 侧**拼接（`"根据以下课堂材料分步答疑…材料：" + context + "\n问题：" + question`）
- `workers/ai/worker.py:484` — `route` 缺失时回退到默认 provider/model
- `workers/ai/cloud_api.py:79` — `timeout=45 if body is None else 300`，**单值 socket 超时，不是总时限**
- `workers/ai/cloud_api.py:122` — `"store": False`（Responses 协议）
- `workers/ai/cloud_api.py:128-129` — 先取凭据，再 `send`
- `workers/ai/cloud_api.py:130-135` — 响应解析；空文本在 HTTP 200 之后抛 `ValueError`

### 1.6 Rust 侧能看到什么错误

- `apps/desktop/src-tauri/src/ipc.rs:78-85` — `request()` 写帧后 `recv()`
- `apps/desktop/src-tauri/src/ipc.rs:83` — 通道断开 → `"Worker closed before responding"`
- `apps/desktop/src-tauri/src/ipc.rs:116-129` — 读帧；超长或未终止 → 错误
- `apps/desktop/src-tauri/src/ipc.rs:145-160` — `parse_response`：`result` 取 `data`；`error` 只取 `message` 字符串；id/version 不匹配直接报错
- `apps/desktop/src-tauri/src/worker.rs:87` — 每次调用现场生成 uuid 作为 IPC `id`
- `apps/desktop/src-tauri/src/worker.rs:151-156` — legacy 模式看重启退出码，取 stderr 尾部 1800 字符当错误

**关键现状**：`Err(String)` 是唯一的错误载体，**phase 信息在跨进程边界上已经丢失**。`cloud_api.py:81-87` 里"HTTP 拒绝"与"连接失败"被压成两句人类可读文案，Rust 无法据此判断请求是否已离开本机。这是本设计必须同时改协议、而不只是加字段的根因。

### 1.7 同样的漏洞在教室处理流水线上也存在（但今天没有记录行）

- `apps/desktop/src-tauri/src/jobs.rs:177-180` — 云端阶段（`notes`/`cleanup`/`vision`）也走 `worker.call(...)?`
- `apps/desktop/src-tauri/src/jobs.rs:205-207` — 只把 `llm_route` 抄进 `lesson.runs[stage].llm`，**不写 `cloud_requests`**
- `apps/desktop/src-tauri/src/jobs.rs:462-466` — 失败写成 `status = "处理暂停 · {error}"`，`apps/desktop/src-tauri/src/main.tsx` 直接把这句渲染给用户

本设计以 `tutor` 为主战场，但 schema 与错误分类必须能覆盖流水线阶段（`stage` 列），否则同一笔重复计费问题原样留在 `notes` 上。

## 2. 术语与不变量

| 概念 | 定义 |
|---|---|
| Attempt | 一次**物理执行**：一条 `cloud_requests` 行，`attempt_id` 唯一 |
| Fingerprint | 一次**逻辑请求**的身份：`sha256(stage, provider, model, context, question, image_sha256)` |
| State | `pending` / `succeeded` / `failed` / `unknown` / `abandoned` |
| ErrorClass | `pre_send` / `rejected` / `ambiguous` / `result_unusable` / `worker_lost` |

**"同一逻辑请求重发时标识相同"的正确解读**：相同的是 **Fingerprint**，不是 `attempt_id`。
`attempt_id` 每次执行必须唯一（唯一索引强制），否则合法的用户重跑会被数据库挡住，或者两次计费被写成一行、账单不可审计。

不变量：

- **I1 先记录后发送**：任何离开本机的云端字节，之前必须已提交一条 `state='pending'` 行。
- **I2 终态不可回退**：`succeeded`/`failed`/`abandoned` 不再被自动改写。
- **I3 只有 `pre_send` 允许自动重发**：其余错误一律不得自动重发（自动重试上限见 §6.4）。
- **I4 `unknown` 只能由用户改写**，改写结果只能是新 attempt（`retry_of` 指向旧行）或 `abandoned`。
- **I5 历史行不得当作可恢复依据**：`attempt_id IS NULL` 的行是 v4 之前的记录，不参与任何扫描与恢复。

## 3. Schema v4 迁移（最关键）

### 3.1 需要哪些列，为什么

| 列 | 类型 | 默认 | 用途 | 不接受的替代方案 |
|---|---|---|---|---|
| `attempt_id` | TEXT | NULL | 物理执行标识，唯一索引载体 | 用 `rowid` 代替：无法在发送前持有它 |
| `retry_of` | TEXT | NULL | 用户决定重跑时指向旧 attempt，构成重试链 | 只存 `attempt_no`：丢分支关系 |
| `attempt_no` | INTEGER | 1 | 第几次尝试同一 fingerprint | — |
| `state` | TEXT | `'succeeded'` | 状态机 | 用 `failed_at` 非空推断：无法表达 unknown |
| `stage` | TEXT | `'tutor'` | `tutor`/`notes`/`cleanup`/`vision` | 从 `model` 反推：不可能 |
| `provider` | TEXT | NULL | 同一 model 名跨 provider 有歧义 | 拼进 `model`：破坏现有读取 |
| `request_fingerprint` | TEXT | NULL | 逻辑请求身份 | — |
| `error_class` | TEXT | NULL | 分类留痕，供 UI 决定允许哪些动作 | 只存自然语言文案：无法判定 |
| `error_http` | INTEGER | NULL | 4xx/5xx 数值 | — |
| `finished_at` | TEXT | NULL | 终态时刻 + 耗时 | 用 `sent_at`：它是开始时刻 |

**不新增** `error_detail`：完整错误文本可能含敏感内容（`docs/product/cloud-providers.md:63` 已禁止），
错误文案继续走瞬时通道（`main.rs:293` → `main.tsx:601`），只把**分类**持久化。

### 3.2 具体 SQL（已在本机 SQLite 3.49.1 上对 v3 夹具实跑通过）

```sql
-- v4：durable attempts。注意：SQLite 的 ALTER TABLE ADD COLUMN 不允许非常量默认值
-- （CURRENT_TIMESTAMP / 括号表达式都会被拒绝），所以新列只允许「常量默认 或 可空」。
ALTER TABLE cloud_requests ADD COLUMN attempt_id TEXT;
ALTER TABLE cloud_requests ADD COLUMN retry_of TEXT;
ALTER TABLE cloud_requests ADD COLUMN attempt_no INTEGER NOT NULL DEFAULT 1;
ALTER TABLE cloud_requests ADD COLUMN state TEXT NOT NULL DEFAULT 'succeeded';
ALTER TABLE cloud_requests ADD COLUMN stage TEXT NOT NULL DEFAULT 'tutor';
ALTER TABLE cloud_requests ADD COLUMN provider TEXT;
ALTER TABLE cloud_requests ADD COLUMN request_fingerprint TEXT;
ALTER TABLE cloud_requests ADD COLUMN error_class TEXT;
ALTER TABLE cloud_requests ADD COLUMN error_http INTEGER;
ALTER TABLE cloud_requests ADD COLUMN finished_at TEXT;

-- 一个 attempt 只能有一行；历史行 attempt_id 为 NULL，不受约束（SQLite 唯一索引允许多个 NULL）
CREATE UNIQUE INDEX IF NOT EXISTS cloud_attempt_id
    ON cloud_requests(attempt_id) WHERE attempt_id IS NOT NULL;

-- 启动扫描：找非终态行 + 按开始时间排序
CREATE INDEX IF NOT EXISTS cloud_attempt_open
    ON cloud_requests(state, sent_at);
```

`state` 的取值域**无法用 CHECK 迁移进来**（`ALTER TABLE` 不能加 CHECK，且新建库与迁移库会不一致），
因此靠 `CloudAttemptState` 枚举 + 单元测试约束（§7.1），文档在此明确记录这一取舍。

### 3.3 迁移代码的形态（照 `schema.rs` 现有风格）

```rust
const SCHEMA_VERSION: u32 = 4;
// SCHEMA 常量保持 v0 引导用的 5 列 cloud_requests 不动；新列一律走 v4 补丁，
// 否则「v0 新建的库已带新列 + 又执行 ALTER」会 duplicate column name。
const CLOUD_ATTEMPT_SCHEMA: &str = "…§3.2 的 10 条 ALTER + 2 条 CREATE INDEX…";

// migrate_library_schema 内：
match version {
    SCHEMA_VERSION => return Ok(()),
    0..=3 => {}
    newer => return Err(format!("此课堂库的版本为 {newer}，请用支持它的应用打开")),
}
// …快照、Immediate 事务、二次读版本，均保持不变…
if version < 4 {
    tx.execute_batch(CLOUD_ATTEMPT_SCHEMA).map_err(err)?;
}
tx.pragma_update(None, "user_version", SCHEMA_VERSION).map_err(err)?;
tx.commit().map_err(err)
```

要点：`version == 0` 的新库也走 `if version < 4`，因为基础 `SCHEMA` 里**故意**只建 5 列。
顺序必须是「先建旧表，再统一 ALTER」，这样新库与老库的列顺序完全一致（已实测列顺序见 §3.6）。

### 3.4 老数据怎么标

- `state` 由 `ADD COLUMN ... DEFAULT 'succeeded'` 回填为 `succeeded`：历史行确实都是成功返回后才插入的（`main.rs:285-289`），这个默认值**不是猜测，是现状的忠实描述**。
- `attempt_id` 保持 `NULL`：不伪造标识。语义写入文档与 UI：**v4 之前的历史请求不可恢复、不可重试依据**（I5）。
- `attempt_no` 回填 1；`stage` 回填 `'tutor'`（`cloud_requests` 的唯一写入点是 tutor，见 §1.3）；`provider` 保持 `NULL`（历史行没记，`NULL` 即"未知"，不得从 `model` 猜）。
- **不做** dedupe/合并：历史行的审计价值大于整洁。

### 3.5 迁移失败如何回滚

三层，全部复用现有机制：

1. **事务层**：整个 v4 补丁在 `TransactionBehavior::Immediate` 里（`schema.rs:64-66`），任一 ALTER 失败 → `tx` drop → 全部回滚，`user_version` 仍是 3。已实测（§3.6 第 6 项）。
2. **快照层**：迁移前 `create_database_snapshot` 已把 v3 库写到 `schema-3-<uuid>/classroom.db`（`schema.rs:56-62` + `backup.rs:15-34`）；快照失败则不进入迁移（`backup.rs:20-32`）。恢复入口 `restore_database_snapshot`（`backup.rs:37-47`）。
3. **启动层**：v4 写入失败后，旧版（3.x）打开会因 `user_version=3` 正常继续；若已成功升到 4，3.x 会命中 `schema.rs:53` 的 `newer` 拒绝 —— 这是**单向升级**，回退只能靠第 2 层的快照。见 §3.7 风险。

### 3.6 已实测证据（本机 sqlite3 3.49.1，对 v3 夹具执行）

```
PASS CURRENT_TIMESTAMP default rejected (Cannot add a column with non-constant default)
PASS expression default rejected (Cannot add a column with non-constant default)
PASS column order [... 'images','attempt_id','retry_of','attempt_no','state','stage',
                   'provider','request_fingerprint','error_class','error_http','finished_at']
PASS history marked succeeded/tutor/1/NULL
PASS user_version == 4
PASS multiple NULL attempt_id allowed
PASS duplicate attempt_id refused (UNIQUE constraint failed: cloud_requests.attempt_id)
PASS rollback restores v3 columns ['sent_at','model','usage','text_chars','images']
PASS rollback keeps user_version == 3
```

（SQLite 版本差异：`rusqlite 0.32` bundled 约 3.46，partial index 自 3.8.0 起可用，不受影响。）

### 3.7 升级到 v4 的跨系统影响（必须同 PR 处理，否则会红）

| 位置 | 现状 | 为什么会被打红 |
|---|---|---|
| `apps/desktop/src-tauri/tests/schema_migration.rs:40` | `assert_eq!(version(&db), 3)` | 迁移后是 4 |
| `apps/desktop/src-tauri/tests/schema_migration.rs:64` | 用 `user_version = 5` 模拟"未来版本" | 仍可用，但建议抬到 6，避免与真实 v4 语义混淆 |
| `tests/integration/update-slots.ps1:34` | 夹具 `PRAGMA user_version = 3` | 新候选会迁移，需改成 4 |
| `tests/integration/update-slots.ps1:54` / `:157` / `:166` | 用 `user_version = 4` 模拟"未来/不兼容"并断言被拒 | **与真实 v4 冲突**，必须改成 5 |
| `tests/integration/update-slots.ps1:84` | `data_schema=3` | 候选清单必须写 4 |
| `tests/integration/update-slots.ps1:139-141` | `data_contract='classroom-v3'` | 契约名需升 `classroom-v4` |
| `scripts/release/launch-classroom.ps1:142` | 拒绝契约或 schema 不同的槽位切换 | v3 与 v4 槽位不能共用一个课堂库（预期行为，但意味着**升级后无法就地回退到 3.x 程序**） |
| `apps/desktop/src-tauri/src/candidate.rs:76-80` / `:118` | 库版本必须等于槽位登记的 schema | 候选登记与新库版本必须同步 |

## 4. 幂等标识

### 4.1 生成位置：Rust 侧，发送前

- 生成点：`main.rs` 的 `tutor()` 里，`check_cloud_route`（`main.rs:271`）通过之后、`call_worker`（`main.rs:284`）之前。
- 为什么不在 worker 侧：worker 是无状态子进程（`worker.rs:68` 每次 `Session::spawn`），不知道这是第一次还是用户第三次点"提问"，也没有数据库句柄；它无法保证"先记录后发送"（I1）。
- 用什么：`uuid::Uuid::new_v4()`。桌面 crate 已依赖 `uuid = { version = "1", features = ["v4"] }`（`apps/desktop/src-tauri/Cargo.toml`），`worker.rs:87` 已在用同一 API。
- 格式约束：worker 的请求 id 长度上限 64（`worker.py:652`），UUID v4 为 36 字符，可以直接把 `attempt_id` 塞进 IPC 信封的 `id` 字段，让回包天然携带归属。

### 4.2 Fingerprint：覆盖"逻辑请求"，而不是"线上字节"

```rust
pub fn request_fingerprint(
    stage: &str, provider: &str, model: &str,
    context: &str, question: &str, image_sha256: Option<&str>,
) -> String // sha256 hex，字段按「长度前缀 + 内容」拼接，避免拼接歧义
```

- 桌面 crate 已有 `sha2 = "0.10"`，`crates/storage/src/artifact.rs:3,15` 是现成用法（`format!("{:x}", Sha256::digest(&buffer))`）。
- `image_sha256` 用附图的文件字节，而不是路径（路径不稳定）。
- **口径诚实说明**：prompt 的最终文本由 Python 拼接（`worker.py:481`），所以 Rust 侧算的是"用户意图的同一性"，不是"线上 body 的哈希"。若将来把 prompt 模板搬到 Rust / `prompts/`，口径会自动变严。worker 可在回包里附带一个 `wire_fingerprint` 仅供审计，**不参与判定**。

### 4.3 复用判定（这是"不自动重试"的落地闸门）

发送前按 `(request_fingerprint, state)` 查最近一条：

| 查到的情况 | 动作 |
|---|---|
| 无记录 | 正常执行 |
| 最近一条 `succeeded` 且 < 5 分钟 | 直接把结果当重复提交拦下，提示"刚才已成功，是否重复提问"（防双击） |
| 最近一条 `pending` | **不发送**，直接报"上一次请求还在进行/状态未定"，转 §6 |
| 最近一条 `unknown` | **不发送**，走 §5 的未知态确认流程 |
| 最近一条 `failed(pre_send)` / `failed(rejected)` | 允许用户重试，新 `attempt_id` + `retry_of=旧id` |
| 最近一条 `failed(result_unusable)` | 允许用户重试，但 UI 必须写明"上一次已经产生费用" |
| 最近一条 `abandoned` | 允许重试，新 attempt |

`attempt_no = 同 fingerprint 的历史行数 + 1`，在 `begin_attempt` 的同一事务里算。

### 4.4 云端 API 是否支持幂等键（现状与限制）

对我们实际使用的 4 个端点和 2 种协议（`cloud_api.py:10-15`、`:101-108`）：

| Provider | 现状 | 结论 |
|---|---|---|
| OpenAI（`/v1/responses`） | 支持请求头 `Idempotency-Key`，同键重复提交在保留窗口内返回同一响应 | 可用，但**我们没发**（`cloud_api.py:73-74` 的 headers 里没有） |
| DeepSeek（`/chat/completions`） | 无公开的服务端幂等键语义 | 不可用 |
| OpenCode Console（`/openai/v1/responses`） | 未在本仓库文档中出现幂等说明 | 不可假定可用 |
| OpenCode Go（`/openai/v1/…`） | 已有会话头 `x-opencode-session`（`cloud_api.py:75-76`），是**会话/额度分组**语义，不是幂等语义 | 不可当幂等键用 |

因此：

1. **不能把方案建立在服务端幂等能力上**——4 个 provider 里最多 1 个可用。
2. 发送 `Idempotency-Key: <attempt_id>` 是**增量收益**：对支持的 provider，它能把"unknown 后用户选择重跑"从"可能双计费"降级为"服务端去重"，但不能当作正确性前提，只能当作优化项（Shipped behind provider capability 判断）。
3. 在只有 1/4 provider 支持的现状下，正确性必须由本地状态机（§6）保证。

## 5. 错误分类

### 5.1 判定必须在哪一层做

`cloud_api.py:81-87` 目前把异常压成两句文案，信息不可逆。分类需要三方同时改：

1. **`cloud_api.send` 记 phase**（Python）：知道自己在"连、写、等状态行、读 body"哪一步。
2. **`worker.py:656-663` 的 `error` 帧加字段**（Python）：`{"type":"error","message":…,"phase":…,"http":…,"retryable":…}`。
3. **`ipc.rs:154-157` 读这些字段**（Rust）：产出 `WorkerFailure { class, http, message }`，而不是 `Err(String)`。

### 5.2 Phase 与 urllib 的真实异常面（照 `cloud_api.py:72-87` 的现有实现）

`send()` 用 `urllib.request.build_opener(NoRedirect()).open(request, timeout=…)` 后 `json.load(response)`（`cloud_api.py:78-80`）。据此：

| 观察到的东西 | 真正含义 | phase |
|---|---|---|
| `HTTPError`（`cloud_api.py:81-85`） | 收到了完整状态行+头 | `response` |
| `URLError(reason=gaierror)` | DNS 未解析，TCP 未建立 | `pre_send` |
| `URLError(reason=ConnectionRefusedError)` | TCP 被拒 | `pre_send` |
| `URLError(reason=SSLError/SSLCertVerificationError)` | 握手失败，未写出 HTTP 请求 | `pre_send` |
| `URLError(reason=TimeoutError)` | **连接超时与等待状态行超时被 urllib 合并**，不能证明未发送 | `ambiguous` |
| `URLError` 其它（`BadStatusLine`/`RemoteDisconnected`/reset） | 已发出但结局不明 | `ambiguous` |
| `TimeoutError`/`OSError` 从 `json.load(response)` 抛出 | **已拿到 200 状态行**，读 body 失败 | `response_partial` |
| `KeyError`/`ValueError`（`cloud_api.py:134-135`） | HTTP 200 且解析完，结果不可用 | `response_complete` |
| `MissingCredential`/`ValueError`（`cloud_api.py:30-31,99,107,128`） | 完全在本地失败，未触发网络 | `pre_send` |
| worker 进程退出/被杀 | Rust 侧只能看到 `ipc.rs:83` 的通道断开 | `worker_lost` |
| 回包到达但 `ipc.rs:126` 超长/未终止、`ipc.rs:146` id 不匹配 | 请求已执行，结果不可用 | `result_unusable` |

**已知残余模糊**：`URLError(TimeoutError)` 无法区分"没连上"和"连上了但没等到状态行"。要彻底消除，需要把 `send()` 改写成 `http.client.HTTPSConnection` 分步调用（`connect()` → `request()` → `getresponse()` → `read()`）。
代价是重写网络路径并重跑全部 provider 冒烟测试。**建议第一期接受这个模糊**，按 ambiguous 处理（保守方向：不重试），并把"phase 精度提升"列为独立的第二阶段。理由：模糊的代价是"少数本可安全重试的请求变成需要用户点一下"，而不是"重复计费"。

### 5.3 错误分类表

| 错误类型 | HTTP | 可安全重试 | ErrorClass → 状态 | 理由 |
|---|---|---|---|---|
| 缺少/无效凭据（`cloud_api.py:49`） | — | ✅ 是 | `pre_send` → `failed` | 本地前置失败，网络未被触碰 |
| 路由/模型校验失败（`main.rs:457-468`、`cloud_api.py:98-107`） | — | ✅ 是 | `pre_send` → `failed` | 未进入网络层 |
| worker 启动失败、python 缺失（`worker.rs:160-198`） | — | ✅ 是 | `pre_send` → `failed` | 子进程都没起来 |
| 帧超限被拒（`ipc.rs:89-91`） | — | ✅ 是 | `pre_send` → `failed` | 写不出去，请求未发出 |
| DNS 失败 | — | ✅ 是 | `pre_send` → `failed` | 无 TCP，服务端无感知 |
| 连接被拒 / 无路由 | — | ✅ 是 | `pre_send` → `failed` | 无请求写出 |
| TLS 握手失败 / 证书校验失败 | — | ✅ 是 | `pre_send` → `failed` | 握手阶段未传输 HTTP 正文 |
| 连接超时（TCP 建立阶段，能被单独识别时） | — | ✅ 是 | `pre_send` → `failed` | 同上；**当前 urllib 下与下一行合并，按下一行处理** |
| 请求超时（等待状态行） | — | ❌ 否 | `ambiguous` → `unknown` | 请求可能已完整送达 |
| 响应超时（已收到状态行，读 body 超时） | 200 | ❌ 否 | `ambiguous` → `unknown` | 服务端已受理 |
| 连接中途重置 / `RemoteDisconnected` | — | ❌ 否 | `ambiguous` → `unknown` | 无法证明未被处理 |
| 400 参数/协议不支持 | 400 | ✅ 是（需改配置） | `rejected` → `failed` | 服务端拒绝且未推理；重发同样会拒，自动重试无意义 |
| 401 凭据无效 | 401 | ✅ 是（需改 Key） | `rejected` → `failed` | 鉴权层拒绝，未计费 |
| 402 余额不足 | 402 | ✅ 是（需充值） | `rejected` → `failed` | 同上 |
| 403 权限/区域/模型无权 | 403 | ✅ 是（需改配置） | `rejected` → `failed` | 同上 |
| 404 模型或路径不存在 | 404 | ✅ 是（需改配置） | `rejected` → `failed` | 同上 |
| 422 语义不可处理 | 422 | ✅ 是（需改输入） | `rejected` → `failed` | 同上 |
| 429 限流/额度 | 429 | ✅ 是（可退避） | `rejected` → `failed` | 服务端明确拒绝，未推理 |
| 3xx（`NoRedirect` 生效，`cloud_api.py:57-60`） | 301/302/307/308 | ✅ 是（需查端点） | `rejected` → `failed` | 端点返回重定向，未处理正文 |
| 500 内部错误 | 500 | ❌ 否 | `ambiguous` → `unknown` | 可能已推理后才失败 |
| 502/503 网关/不可用 | 502/503 | ❌ 否 | `ambiguous` → `unknown` | **保守**：无幂等键时无法证明未处理 |
| 504 网关超时 | 504 | ❌ 否 | `ambiguous` → `unknown` | 后端可能已完成 |
| HTTP 200 但 body 无法解析 / 空文本 | 200 | ❌ 否 | `result_unusable` → `failed` | 已完成且**必然已计费**；重发等于再买一次 |
| worker 进程崩溃 / 被终止 | — | ❌ 否 | `worker_lost` → `unknown` | 崩溃前是否已回包不可知 |
| worker 已回包但 Rust 读帧失败（`ipc.rs:126`） | — | ❌ 否 | `result_unusable` → `failed` | 服务端已完成 |
| worker 已回包但 id/版本不匹配（`ipc.rs:146`） | — | ❌ 否 | `result_unusable` → `failed` | 同上，且暴露协议缺陷 |
| DB 写入失败但答案在内存 | — | —（不重发） | 保持 `pending`，重试的是**落库**而不是请求 | 见 §6.3 恢复路径 |

**需要明确标注的假设**：429/4xx"未计费"是按 HTTP 语义推断的，本仓库没有任何 provider 账单实测证据。若某 provider 对 429 也计费，这张表要单独修一行。这是 §11 的决策项之一。

### 5.4 5xx 的处理取向（值得单独说）

把 5xx 归到 `unknown` 会让"服务端挂了"这种最常见的故障变成"需要用户确认"，体验上有成本。
反对放宽的理由：`cloud_requests` 存在的意义就是账单正确；`docs/product/cloud-providers.md:83` 已经写了"对无法确认是否已执行的请求，不得盲目无限重试"。放宽需要服务端幂等键支持，而 §4.4 显示 4 个 provider 里最多 1 个支持。
**建议**：`unknown` 的文案区分"服务端错误（通常未计费）"与"超时/断连（可能已计费）"，用文案吸收体验成本，而不是用状态机吸收。

## 6. 状态收敛

### 6.1 写入时机

```
check_cloud_route(cloud, &route)?            // main.rs:271 现有
let attempt = new_attempt(...);              // uuid + fingerprint + attempt_no
// 闸门：同 fingerprint 最近一条是 pending/unknown → 直接返回 Unknown 结果，不发送
begin_attempt(&db, &attempt)?;               // INSERT state='pending'，独立事务并提交
let reply = call_worker(&app, req, attempt.id)?;
```

必须在 `call_worker` **之前**提交（I1）。`sent_at` 由表的 `DEFAULT CURRENT_TIMESTAMP` 填，语义正式改为"尝试开始时刻"。

### 6.2 终态判定

| 结果 | 写法 |
|---|---|
| 回包成功且 `answer` 非空 | `state='succeeded'`, `model`, `usage`, `finished_at` |
| `class=pre_send` | `state='failed'`, `error_class`, `error_http`, `finished_at` |
| `class=rejected` | 同上 |
| `class=result_unusable` | 同上（UI 必须写"已产生费用"） |
| `class=ambiguous` / `worker_lost` | `state='unknown'`, `error_class`, `finished_at` |
| 进程在 `pending` 时退出 | 下次启动由 §6.4 收敛为 `unknown` |
| 用户点"放弃" | `state='abandoned'` |

非云端（`cloud=false`）路径完全不碰这张表（保持 `main.rs:290` 的本地分支行为）。

### 6.3 恢复路径（"能证明已完成 → 尝试恢复结果"）

两种可恢复情形，**都不重新发请求**：

1. **回包成功但落库失败**（`main.rs:286` 的 `state.db.lock()` 失败、`execute` 失败）：答案仍在栈上，`finish_attempt` 在短重试（如 3 次 × 200ms）内成功即收敛为 `succeeded`；仍失败则保持 `pending`，把答案连同 `attempt_id` 一起作为返回值交给 UI（用户至少拿到了答案），DB 侧下次启动按 §6.4 处理。**不得**因为"没记上账"就重发。
2. **进程崩溃后恢复（可选阶段）**：让 worker 在回包前把响应落到 `derived/cloud/<attempt_id>.json`，启动扫描发现 `pending` 且存在该文件 → 直接收敛为 `succeeded` 并回填 `model/usage`。
   代价：云响应（含课堂材料摘要）明文多落一份盘。这与现有 `derived/artifacts` 的现状一致，但属于**产品决策**（§11），不进第一期。

### 6.4 启动扫描与阈值

```rust
// main.rs setup() 里，紧跟现有作业恢复循环（main.rs:524-540）之后
let converged = classroom_storage::converge_stale_attempts(&mut db, 0)?;
```

**为什么 grace 可以是 0**：应用是单实例（`main.rs:509` `tauri_plugin_single_instance`），
启动瞬间不可能存在本进程发出的在途云端请求。因此任何启动时仍为 `pending` 的行，**定义上**就是孤儿，无需按"多久算超时"猜。

- 收敛 SQL：
  ```sql
  UPDATE cloud_requests
     SET state='unknown', error_class=COALESCE(error_class,'worker_lost'),
         finished_at=COALESCE(finished_at, strftime('%Y-%m-%d %H:%M:%S','now'))
   WHERE state='pending'
     AND sent_at < strftime('%Y-%m-%d %H:%M:%S','now', ?1);   -- ?1 = '-N seconds'
  ```
- 运行期看门狗：`tutor` 走 `spawn_blocking`（`main.rs:269`），且**没有** `JobControl`（对比 `jobs.rs:139` 的 `Worker::for_profile(..., control)`），Rust 侧无法取消在途调用。所以运行期只能靠 worker 自己的 `timeout`（`cloud_api.py:79`：body 非空时 300s）。
  建议：轻量看门狗只做**记账**——`pending` 超过 `300s + 30s` 仍在 → 标 `unknown` 并在 UI 提示，**不杀进程**（杀进程只会把 ambiguous 变 worker_lost，结论一样，但会丢上下文）。
- `unknown` 保留期：不自动删除（默认永久保留，仅统计用）。清理策略见 §11 决策项。

### 6.5 用户看到什么、能做什么

`unknown` 行的 UI 必须包含四项事实：**provider/model**、**发送时间**、**发送了什么（字符数/是否含图）**、**为什么不确定**（分类文案）。允许的动作只有两个：

- 「我认为未执行，重新提问」→ 新 attempt（`retry_of` 指向旧行），UI 明确"可能产生第二次费用"
- 「不再重试」→ `abandoned`

不提供"自动重试"按钮。`failed(pre_send/rejected)` 行则直接给"修正后重试"，无需确认。

## 7. 接口草案

### 7.1 类型与签名（已用 `rustc --edition 2021` 编译通过；`rusqlite::Connection`/`uuid`/`sha2` 在自检里用桩替代）

```rust
// crates/storage/src/attempt.rs（新增模块，pub use 到 lib.rs）

pub type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CloudErrorClass { PreSend, Rejected, Ambiguous, ResultUnusable, WorkerLost }

impl CloudErrorClass {
    pub fn as_str(self) -> &'static str;          // "pre_send" …
    pub fn parse(value: &str) -> Option<Self>;
    pub const ALL: [Self; 5];
    pub fn safe_to_resend(self) -> bool;          // 仅 PreSend 为 true
    pub fn terminal_state(self) -> CloudAttemptState; // Ambiguous/WorkerLost → Unknown
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudAttemptState { Pending, Succeeded, Failed, Unknown, Abandoned }

impl CloudAttemptState {
    pub fn as_str(self) -> &'static str;
    pub fn parse(value: &str) -> Option<Self>;
    pub const ALL: [Self; 5];
    pub fn is_open(self) -> bool;                 // Pending
    pub fn needs_user_decision(self) -> bool;     // Unknown
}

pub struct NewAttempt<'a> {
    pub attempt_id: &'a str,
    pub attempt_no: i64,
    pub retry_of: Option<&'a str>,
    pub stage: &'a str,          // "tutor" | "notes" | "cleanup" | "vision"
    pub provider: &'a str,
    pub model: &'a str,
    pub fingerprint: &'a str,
    pub text_chars: i64,
    pub images: bool,
}

pub struct CloudAttempt {
    pub attempt_id: String, pub attempt_no: i64, pub retry_of: Option<String>,
    pub stage: String, pub provider: Option<String>, pub model: Option<String>,
    pub state: CloudAttemptState,
    pub error_class: Option<CloudErrorClass>, pub error_http: Option<u16>,
    pub sent_at: String, pub finished_at: Option<String>,
    pub text_chars: Option<i64>, pub images: Option<i64>,
}

pub struct AttemptOutcome {
    pub state: CloudAttemptState,
    pub model: Option<String>,
    pub usage_json: Option<String>,
    pub error_class: Option<CloudErrorClass>,
    pub error_http: Option<u16>,
}

pub fn begin_attempt(db: &Connection, attempt: &NewAttempt<'_>) -> Result<()>;
pub fn finish_attempt(db: &Connection, attempt_id: &str, outcome: &AttemptOutcome) -> Result<()>;
pub fn open_attempts(db: &Connection) -> Result<Vec<CloudAttempt>>;
pub fn converge_stale_attempts(db: &mut Connection, grace_seconds: i64) -> Result<Vec<CloudAttempt>>;
pub fn record_user_decision(db: &Connection, attempt_id: &str, decision: CloudAttemptState) -> Result<()>;
pub fn latest_attempt_for_fingerprint(db: &Connection, fingerprint: &str) -> Result<Option<CloudAttempt>>;

pub fn request_fingerprint(
    stage: &str, provider: &str, model: &str,
    context: &str, question: &str, image_sha256: Option<&str>,
) -> String;
```

桌面侧（保持旧调用点不动的兼容写法）：

```rust
// apps/desktop/src-tauri/src/worker.rs
pub struct WorkerFailure {
    pub class: classroom_storage::CloudErrorClass,
    pub http: Option<u16>,
    pub message: String,
}
impl From<WorkerFailure> for String {
    fn from(failure: WorkerFailure) -> Self { failure.message }   // 让既有 `?` 全部继续编译
}

impl<'a> Worker<'a> {
    pub(super) fn call_with_attempt(
        &mut self, request: Value, attempt_id: Option<&str>,
    ) -> std::result::Result<Value, WorkerFailure>;

    #[allow(dead_code)]
    pub(super) fn call_worker_compat(app: &tauri::AppHandle, request: Value) -> Result<Value>;
}
```

`impl From<WorkerFailure> for String` 是这次改动的关键降本手段：`jobs.rs:180`、`main.rs:284/328/415/430/439/449` 等 8 处 `call_worker(...)?` 保持原样即可编译，可以分批迁移。

### 7.2 `tutor()` 目标形态（伪代码，不是可直接提交的补丁）

```rust
let state = app.state::<Store>();
check_cloud_route(cloud, &route)?;
if !cloud {                     // 本地路径完全不动
    return call_worker(&app, json!({...})).map_err(String::from);
}
let (provider, model) = route_parts(&route).ok_or("云端处理需要先选择服务与模型")?;
let fingerprint = request_fingerprint("tutor", provider, model, &context, &question, image_hash.as_deref());

let db = state.db.lock().map_err(err)?;
if let Some(previous) = latest_attempt_for_fingerprint(&db, &fingerprint)? {
    if previous.state.is_open() || previous.state.needs_user_decision() {
        return Ok(json!({"status":"unsettled","attempt":previous}));  // 不发请求
    }
    let _ = previous;
}
let attempt = NewAttempt { attempt_id:&Uuid::new_v4().to_string(), attempt_no:next_no(&db,&fingerprint)?, .. };
begin_attempt(&db, &attempt)?;   // I1
drop(db);

let outcome = match call_worker_with_attempt(&app, request, Some(attempt.attempt_id.as_str())) {
    Ok(reply) => AttemptOutcome { state: CloudAttemptState::Succeeded, model: .., usage_json: .., .. },
    Err(failure) => AttemptOutcome { state: failure.class.terminal_state(), error_class: Some(failure.class), error_http: failure.http, .. },
};
finish_attempt(&state.db.lock().map_err(err)?, &attempt.attempt_id, &outcome)?;
```

返回类型要从 `Result<Value>` 变成能表达"未决"的形状（`{"status":"unsettled", …}`），这会改 `main.tsx:903` 的消费方式 —— 属于必经的接口变更，见 §8。

## 8. UI 提示点（只描述位置与内容，不设计视觉）

| 位置 | 现状 | 需要什么 |
|---|---|---|
| 答疑表单（`main.tsx:886-912`） | 只有一个授权 `confirm`（`:891-901`），错误统一走 `setError(String(e))`（`:601`） | 1) 提交前若命中 unsettled，不发送，展示"上一次请求状态未定"块；2) 两个互斥动作按钮（重发/放弃）；3) 重发前的二次确认文案要写"可能第二次计费" |
| 答疑结果区（`main.tsx:954-961`，已有 `aria-live="polite"`） | 只渲染 `answer` | 增加"未决"态渲染槽；未决时不得显示成"失败" |
| 设置页"发送测试问题验证 API"（`main.tsx:2516-2536`） | 成功才 `setApiStatus(...)`，失败由 `action` 弹通用错误 | 同样走 attempt 记账；未知态时文案改为"连接测试结果未知（可能已计费）" |
| 课堂列表状态（`jobs.rs:462-466` → `main.tsx` 列表渲染） | 失败统一 `处理暂停 · {error}` | 至少区分"可安全重试"与"状态未知需确认"两类措辞 |
| 云端请求记录（**新增**） | 无任何读路径（§1.3） | 需要一个能列出 `unknown` 行的入口，否则状态无处安放；这是本设计的硬前置，不是装饰 |
| 隐私/授权文案（`cloud-providers.md:26-37`） | 已有发送范围确认 | 在确认框里补一句"若结果未知，不会自动重发" |

## 9. 测试矩阵

### 9.1 存储层（`apps/desktop/src-tauri/tests/`）

| 输入 | 期望 |
|---|---|
| v3 库（含 2 条历史 `cloud_requests`）→ `migrate_library_schema` | `user_version=4`；历史 2 行 `state='succeeded'`,`attempt_id IS NULL`,`attempt_no=1`,`stage='tutor'`；列顺序如 §3.6 |
| v0 空库 → 迁移 | 建表后同样 15 列，列顺序与迁移库一致 |
| 迁移中注入失败（如临时表名冲突） | `user_version` 仍为 3；`cloud_requests` 仍 5 列；快照目录存在 |
| 同一 `attempt_id` 插入两次 | 第二次 UNIQUE 失败 |
| 三条 `attempt_id IS NULL` 的行 | 全部允许（历史行不受唯一约束） |
| `begin_attempt` → `finish_attempt(Succeeded)` | 一行，`state='succeeded'`,`finished_at` 非空 |
| `begin_attempt` → 不改 → `converge_stale_attempts(0)` | `state='unknown'`,`error_class='worker_lost'`,`finished_at` 非空 |
| `record_user_decision(id, Succeeded)` | 返回 Err（只有 `Abandoned` 允许） |
| `open_attempts` | 只返回 `pending` |
| 同 fingerprint 第二次 `begin_attempt` | `attempt_no=2`，`attempt_id` 不同 |

### 9.2 分类（离线、不打网络）

| 输入 | 期望 |
|---|---|
| `MissingCredential` | `pre_send` → `failed`，`error_http=None` |
| `URLError(gaierror)` | `pre_send` |
| `URLError(SSLCertVerificationError)` | `pre_send` |
| `URLError(TimeoutError)` | `ambiguous` → `unknown` |
| `HTTPError(401)` | `rejected` → `failed`，`error_http=401` |
| `HTTPError(429)` | `rejected` → `failed`，`error_http=429` |
| `HTTPError(503)` | `ambiguous` → `unknown` |
| 200 但 `json.load` 抛 `TimeoutError` | `ambiguous` → `unknown` |
| 200 且 `answer` 为空（`cloud_api.py:134-135`） | `result_unusable` → `failed` |
| worker 未回包即退出（`ipc.rs:83`） | `worker_lost` → `unknown` |
| 回包超长（`ipc.rs:126`） | `result_unusable` → `failed` |
| 回包 id 不匹配（`ipc.rs:146`） | `result_unusable` → `failed` |

### 9.3 状态机与闸门

| 输入 | 期望 |
|---|---|
| 无历史 → 一次成功调用 | 发送 1 次，1 行 `succeeded` |
| 已有 `unknown` 同 fingerprint → 再次提交 | **发送 0 次**，返回 unsettled |
| 已有 `pending` 同 fingerprint → 再次提交 | 发送 0 次，返回 unsettled |
| 已有 `failed(pre_send)` → 重试 | 发送 1 次，新行 `retry_of=旧id`，`attempt_no=2` |
| `unknown` → 用户点"重发" | 新 attempt 发出，旧行保持 `unknown`（不覆盖） |
| `unknown` → 用户点"放弃" | 旧行 `abandoned`，发送 0 次 |
| 成功回包但 DB 写失败 | 不重发；返回答案；行仍 `pending`；下次启动收敛为 `unknown` |

### 9.4 集成（`tests/integration/`）

| 输入 | 期望 |
|---|---|
| `update-slots.ps1`（按 §3.7 更新夹具） | 全部断言通过；`data_schema=4` 的槽位可激活；3↔4 槽位切换按预期被拒 |
| 真实 provider 冒烟（人工触发，非 CI） | 401 场景落 `failed(rejected)`；断网场景落 `failed(pre_send)`；中途杀 worker 落 `unknown` |

**测试分层的诚实说明**：9.2 全部可用假的 worker 脚本（写死 `error` 帧）覆盖，不需要真网络；
9.4 的"真实 provider 冒烟"无法进 CI（无凭据），只能人工执行，见 `AGENTS.md` 第 10 节。

## 10. 实施顺序

1. **v4 迁移 + 存储层 API**（`attempt.rs` + `schema.rs` + 迁移测试）。此时功能未接，可独立合并。
2. **同步跨系统常量**：`schema_migration.rs:40`、`update-slots.ps1`（:34/:54/:84/:139-141）、`data_contract` 升 `classroom-v4`。与第 1 步同一 PR，否则 CI 红。
3. **IPC 错误协议**：`worker.py` 的 `error` 帧加 `phase/http/retryable`；`cloud_api.send` 记 phase；`ipc.rs` 读新字段；`WorkerFailure` + `From<WorkerFailure> for String` 兼容层。
4. **`tutor` 接入**：先记账（begin/finish）与闸门，不改返回形状；再改返回形状与 UI。
5. **UI**：未知态块 + 云端请求记录入口。
6. **启动扫描**：`converge_stale_attempts` 接进 `main.rs:524-540` 之后。
7. **（可选，第二阶段）** 流水线阶段 `notes/cleanup/vision` 复用同一套记录（`jobs.rs:177-180`）。
8. **（可选，第三阶段）** `send()` 改 `http.client` 分步以获得精确 phase；`Idempotency-Key` 对支持的 provider 生效。
9. **（可选，第四阶段）** worker 侧结果留底与崩溃恢复。

第 1、2 步必须原子；3 之后每一步都可独立回退（因为只是新增列 + 新增读路径）。

## 11. 不确定与需产品决策的地方

**我不确定的（不要把下面任何一条当结论）**：

1. `429`/`4xx` 是否真的不计费 —— 只按 HTTP 语义推断，仓库内无账单证据。
2. OpenCode（Console/Go）是否支持任何形式的服务端幂等键 —— 仓库文档未提，未核实。
3. `x-opencode-session`（`cloud_api.py:75-76`）对额度/去重的真实语义 —— 只知道它存在，不知道服务端如何用。
4. 各 provider 的 5xx 是否可能在推理完成后才返回 —— 无法从本地观察。
5. 真实库中 `cloud_requests` 现有行数与其 `usage` 内容格式（`main.rs:288` 写的是 `reply["usage"].to_string()`，未返回 usage 时 `cloud_api.py:136` 给 `{}`，落库文本可能是 `"{}"`）—— 未查真实数据，`docs` 只记录 schema。
6. 300s（`cloud_api.py:79`）对视觉模型 + 大图是否够 —— 未实测。
7. 现有 `migrate_library_schema` 在 `schema.rs:70-72` 事务内 `return Ok(())` 时**不 commit 直接返回**（tx 被 drop 回滚）。当前无害（那条路径什么都没写），但 v4 之后若有人在事务内加逻辑就会踩到；本设计不修它，只记录。

**必须由产品决策**：

| 决策点 | 备选 | 影响 |
|---|---|---|
| `unknown` 保留期限 | 永久 / 30 天 / 90 天 | 数据库增长 vs 账单可追溯性 |
| 5xx 是否仍算 `unknown` | 算（保守）/ 仅 502/503 明确不可用时自动重试一次 | 用户体验 vs 重复计费风险 |
| `failed(result_unusable)` 是否允许一键重试 | 允许（带"已计费"警示）/ 禁止 | 用户能否在"结果不可用"时继续 |
| 启动 grace | 0（推荐）/ 60s | 0 依赖单实例前提；若将来允许多实例需重议 |
| 运行期看门狗阈值 | 300s+30s / 更短 | 用户等待 vs 误判 |
| worker 侧结果留底 | 做 / 不做 | 崩溃可恢复 vs 云端内容多一份明文落盘 |
| "云端请求记录"入口是否本期交付 | 是（推荐）/ 后置 | 没有入口，`unknown` 对用户不可见 |
| 成功去重窗口 | 5 分钟 / 关闭 | 防双击 vs 合法的重复提问 |

## 12. 依据索引

| 依据 | 位置 |
|---|---|
| `tutor()` 全程 | `apps/desktop/src-tauri/src/main.rs:260-294` |
| 成功后才 INSERT | `apps/desktop/src-tauri/src/main.rs:285-289` |
| 路由校验 | `apps/desktop/src-tauri/src/main.rs:457-477` |
| 启动恢复循环 | `apps/desktop/src-tauri/src/main.rs:524-540` |
| 单实例 | `apps/desktop/src-tauri/src/main.rs:509` |
| `cloud_requests` DDL | `crates/storage/src/schema.rs:11-14` |
| 迁移函数与版本分派 | `crates/storage/src/schema.rs:6, 43-86` |
| 快照 | `crates/storage/src/backup.rs:15-34, 37-47` |
| `call_worker` | `apps/desktop/src-tauri/src/worker.rs:18-20, 63-104, 132-157` |
| IPC 收发与解析 | `apps/desktop/src-tauri/src/ipc.rs:78-95, 116-129, 145-160` |
| 流水线云端阶段 | `apps/desktop/src-tauri/src/jobs.rs:177-180, 205-207, 462-466` |
| worker tutor 分支 | `workers/ai/worker.py:480-485` |
| worker 错误帧 | `workers/ai/worker.py:656-663` |
| 云端超时与错误压缩 | `workers/ai/cloud_api.py:72-87` |
| 端点与协议 | `workers/ai/cloud_api.py:10-15, 101-108` |
| 响应解析 | `workers/ai/cloud_api.py:130-136` |
| UI 授权确认 | `apps/desktop/src/main.tsx:886-912` |
| UI 错误呈现 | `apps/desktop/src/main.tsx:593-605` |
| 迁移测试断言 | `apps/desktop/src-tauri/tests/schema_migration.rs:40, 64` |
| 升级集成夹具 | `tests/integration/update-slots.ps1:34, 54, 84, 139-141, 157, 166` |
| 候选 schema 校验 | `apps/desktop/src-tauri/src/candidate.rs:76-80, 118` |
| 产品侧重试原则 | `docs/product/cloud-providers.md:82-86` |
| 阶段状态词汇 | `docs/architecture/data-contracts.md:105` |
| 协议变更需三方同步 | `docs/architecture/data-contracts.md:146` |
