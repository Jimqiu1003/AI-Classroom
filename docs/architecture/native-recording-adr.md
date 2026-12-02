# 原生录音：架构决策记录

状态：**已实现并运行**（2.2.0 起）。本文是录音模块的权威 ADR，取代 `recording-phase0-report.md`
中仍在生效的部分并吸收 `recording-phase4-5.md` 的恢复设计。

最后核对：2026-12-01，基线 `c638e68` + 后续可靠性修复。

---

## 1. 采集后端：Handy Recorder

| 项 | 值 |
|---|---|
| crate | `handy-recorder` |
| 版本 | `0.1`（0.1.1） |
| 许可证 | MIT |
| rust-version | 1.88 |
| edition | 2024 |
| 转码层 | `handy-cpal` 0.18.2（cpal 0.18.2 + 一个 PulseAudio 补丁） |
| 结论 | **采用**，不使用 CPAL 直连 |

### 为什么不是 CPAL

CPAL 是 Handy Recorder 底下的那一层。直接用它意味着自己实现：设备枚举与去重、
格式协商（设备给的可能是 f32/i16/u16，可能是 44.1k/48k/16k）、重采样、
设备丢失检测、缓冲统计。这些 Handy Recorder 已经做完并且暴露成 `Sink`。

自写这些的代价不是行数，是**每一处都可能悄悄出错**：格式协商错了会写出变速音频，
设备丢失检测漏了会在拔麦克风时静默停止而界面还显示在录。

### 关于"临时分支"的更正

任务书提到它依赖 `handy-cpal 0.18.2` 临时分支。查证后需要更正：
`handy-cpal` 在 crates.io 上有正式发布版，不是仅 git。它的描述是
*"cpal 0.18.2 with a PulseAudio record-stream fix"*——**这个补丁只影响 Linux**。
Windows 走 WASAPI，不受它影响，而且官方 cpal 的稳定版同样是 0.18.2。

### MSRV

`handy-recorder` 要求 Rust 1.88。项目现有工具链满足，**没有为此升级工具链**。

### 风险与隔离

Handy 是 0.1.x，API 可能变。隔离方式：`recording::capture` 是唯一 `use handy_recorder::*`
的文件，上层只看到 `DeviceInfo` / `CaptureFormat` / `Capture` / `StopOutcome`。
换实现只改那一层。

---

## 2. 三层结构

```text
capture  —— 设备与音频回调（handy-recorder 的唯一接触面）
writer   —— 独立写盘线程（hound），从无锁环取数据
session  —— 状态机与 Manifest（崩溃恢复用）
```

三层之间只用**无锁环**和**原子量**通信。采集线程不知道磁盘存在，写线程不知道麦克风存在。

### 音频回调里不做什么

`RingSink::process_chunk` 只做三件事：

1. 算电平（峰值 / RMS）与波形窗口
2. 把有效帧推进 `rtrb` 无锁环
3. 记录溢出与样本计数

**没有**磁盘 I/O、没有数据库、没有网络、没有阻塞等待、没有 Mutex。

### 缓冲

| 项 | 值 |
|---|---|
| 队列 | `rtrb` 0.4（有界 SPSC） |
| 容量 | `采样率 × 声道 × 5 秒`（48k/2ch = 480 000 f32 ≈ 1.8 MB） |
| 增长 | **不增长**。起录时定，全程不变 |
| 溢出 | 置位 + 计数 + 停止继续塞，不静默丢 |

### 内存

90 分钟实录采样 160 点（覆盖 79.6 分钟）：

| 指标 | 前 1/4 | 后 1/4 | 增长 |
|---|---|---|---|
| 工作集 | 14.8 MB | 14.8 MB | **0.0 MB** |
| 句柄 | 197 | 197 | 0 |

CPU 总计 66 秒，折合单核 1.22%。

---

## 3. WAV 写入

用 `hound` 3.5，PCM 16-bit、设备原生采样率（不重采样）、mono/stereo 跟随设备。

### 两个必须守住的不变式

1. **只在帧边界 flush。** `hound` 的 `update_header`（`flush` 会调）要求已写样本数能被声道数
   整除。逐个样本写时 flush 落在半帧上就返回 `UnfinishedSample`——而 flush 正是检查点本身，
   所以这不是偶发，是必然。
2. **不把整段音频放进内存。** 90 分钟 48k 立体声约 691 MB。

### 检查点（每 5 秒）

顺序即语义：

1. 写完完整帧
2. `flush`（同时更新 WAV 头）
3. **更新 Manifest**（`captured_frames` + `last_checkpoint_at`）

第 3 步曾经**没有调用点**：manifest 在整个录音过程中一直是 `captured_frames: 0`。
后果不是数据丢失，是**误报**——恢复时拿"清单帧数"和"文件帧数"比，记 0 会让每次崩溃都显示
"文件比清单长了几十分钟"，那条提示就失去意义。已修（`writer::write_checkpoint`）。

写 manifest 前检查 status 仍是 `Recording`：已经被别处推进过状态就不往回写，否则停止之后
一次迟到的检查点会把 `completed` 改回 `recording`，下次启动又冒出一条"未收尾"。

### 不依赖 `Drop`

`WavWriter` 的 `Drop` 会尝试 finalize 但**无法报告错误**。这里显式 `flush` + `finalize`
并把错误作为 `Result` 返回，写线程 join 时上抛。

---

## 4. 状态机

```text
Idle → Preparing → Recording → Finalizing → Validating → Importing → Completed
                        ↓           ↓            ↓
                   Interrupted ←────┴────────────┘   （设备丢失 / 溢出 / 写入失败）
```

`State::is_active()` = Preparing | Recording | Finalizing（关窗口拦截、并发保护都按它判断）。
`State::may_hold_audio()` = Recording | Finalizing | Interrupted | Validating（恢复扫描按它找）。

### 只允许一个活动会话

`start()` 在拿锁后检查 `active` 是否已有活跃会话，有则 `AlreadyRecording`。

### 收尾顺序

1. 停采集（此后 sink 不再被调用）
2. `control.finish()` → 写线程排干环并 finalize
3. `join` 写线程，拿 `WriterStats`
4. 校验 WAV（hound 重读、声道数、帧数、非空）
5. 校验通过才把 `.wav.partial` 改名为 `.wav`
6. 写 manifest（`Validating` 或 `Interrupted`）

**校验没过就不改名**——让恢复界面能一眼看出这是没完成的东西。

文件名用 `{session_id}.wav` 构造，**不是** `with_extension("wav")`：后者作用在
`{id}.wav.partial` 上只替换 `.partial`，得到 `{id}.wav.wav`。导入仍然能过（最后一个扩展名
还是 wav），所以这个错不会被 import 测试抓到，只有看一眼文件名才发现。已修。

---

## 5. 文件与恢复

### 目录

```text
<数据根>/recording-staging/
  {session_id}.wav.partial   录音中
  {session_id}.wav           已校验、待导入
  {session_id}.json          Manifest
```

**不与** `crates/storage` 的 `staging/` 混用：那是素材导入的中间目录，这里的是录音的操作日志。

### Manifest

版本化 JSON（`schema_version`），原子写（先 `.json.tmp` 再 rename）。字段：
`session_id` / `status` / `course` / `title` / `date` / `device_name` / `device_id` /
`sample_rate` / `channels` / `bits_per_sample` / `captured_frames` / `dropped_frames` /
`started_at` / `updated_at` / `last_checkpoint_at` / `audio_file` / `interrupted_reason`。

路径一律相对（`audio_file` 只有文件名），不存绝对路径。

### 恢复：信文件，不信清单

`recovery::scan` 对每条清单做三向核对：

| 现象 | 判定 |
|---|---|
| 文件比清单短，超过半秒 | 最后 flush 之后的数据没落盘，按文件为准，报"少了多少" |
| 文件比清单长 | 正常（清单只在检查点时更新），不报 |
| 差距 ≤ 半秒 | flush 粒度，不报 |
| 文件不存在 | 只有清单，**不可保存**，但记录保留 |
| 文件为空 | 不可保存 |

**不自动删除、不自动导入。** 未经用户明确操作不动异常录音。

### 恢复与导入是两步

`recording_recover` 只做"把文件整理成可导入状态"（按文件修正清单、改扩展名），
`recording_import` 才建课堂。分两步是因为用户该在**看到时长之后**再决定要不要建课堂——
直接导入等于让一个可能只有 3 秒的文件悄悄变成一节课堂。

`prepare_for_import` 幂等：重复调用不会重复改名、不会改出第二个文件。

---

## 6. Storage 集成

录音模块的职责到「一个校验合格的 WAV」为止。导入走既有的
`classroom_storage::import_files(..., Sources::Link(vec![audio]))`：

- 内容寻址、SHA-256、去重、课堂登记全部由存储层负责
- 录音文件在库根的 `recording-staging/` 下，与 `objects/` 同卷 → 硬链接零拷贝
- 跨卷时存储层自动退回复制
- **不使用 `Sources::Reference`**：录音文件会被清理，引用会让课堂指向不存在的路径

**导入成功后才清理暂存文件。失败时一个都不删**——录音是用户再也录不出来的东西，
而课堂可以重建。这一条有专门测试（`a_failed_import_keeps_the_recording_on_disk`）。

### 没有 Schema 变更

录音用现有 `lessons` / `assets` / `objects` 表，没有新增字段、没有新的迁移。

---

## 7. 前端通信

### 状态：事件 + 轮询并存

| 通道 | 用途 |
|---|---|
| `recording-status` 事件（200ms，仅变化时） | 任何页面都能感知状态变化 |
| `recording-level` 事件（200ms，录音中） | 电平 |
| `recording-error` 事件 | 缓冲溢出等 |
| `recording-completed` 事件 | 收尾完成 |
| `recording-recovery-available` 事件 | 启动时有未导入的录音 |
| `recording-close-blocked` 事件 | 录音中试图关窗口 |
| `recording_status` 命令（200ms 轮询） | 录音面板在前台时的主数据源 |

事件存在的原因：面板的轮询只在面板显示时跑。用户在别的页面时，溢出和设备断开无人知晓。

### 波形：拉，不是推

前端 30fps 调 `recording_waveform` 拿最近 256 个窗口（每个 30ms，约 7.7 秒）。

不推的理由：推的模式一旦前端掉帧事件就积压，积压的事件按顺序播完会让波形越滚越快，
和真实录音脱节。拉的模式掉帧就是丢帧，画面永远停在"现在"。

只回振幅（`peaks` / `rms`，各 256 个 `u32`），**不回 PCM**。

### ACL

Tauri 2 的自定义命令不需要 ACL，但 core plugin 需要。`capabilities/default.json` 只开两项：

```json
"permissions": ["core:event:default", "core:window:allow-destroy"]
```

没有这个文件时 `listen()` 报 `plugin:event|listen not allowed by ACL`，关窗口保护静默失效。

---

## 8. 关窗口保护

`CloseRequested` + 录音活跃 → `prevent_close()` + `recording-close-blocked` 事件。

**只拦第一次。** 用户点了"继续录音"之后再去点关闭，那是有意为之，第二次放行。
拦死的代价比放行大：窗口关不掉是更糟的故障，而音频即使在最坏情况下也还在 `.partial`
文件里，下次启动能恢复。

`RecordingExitGuard` 的"停止录音并退出"：先 `recording_stop`（finalize + 校验 + 写清单），
**成功之后**才 `window.destroy()`。停止失败就不退出——那时音频还没收尾，走了等于把它丢在
`.partial` 里。

---

## 9. 放弃的方案

| 方案 | 为什么不 |
|---|---|
| CPAL 直连 | 见 §1：格式协商与设备丢失检测要自己写，错得静默 |
| `CollectingSink` | 整段音频在内存里，90 分钟约 691 MB，直接违反内存验收 |
| 为每根波形柱建 DOM 节点 | 一屏 500+ 个节点 = 每帧 500 次 React 协调 |
| 波形用 CSS 动画或随机数 | 那就不是"由真实输入驱动"，静音时也在动，误导用户 |
| 波形走 Tauri 事件推送 | 前端掉帧会积压，波形越滚越快 |
| 原生 `confirm` 做丢弃确认 | WebView2 的对话框标题是 `tauri.localhost 显示`，暴露内部主机名，且阻塞整个应用 |
| `Sources::Reference` 保存录音 | 暂存文件会被清理，课堂会指向不存在的路径 |

---

## 10. 已知限制

- **暂停/恢复录音未实现**。停止是终态。
- **系统声音采集未实现**。只有麦克风。
- **待录时没有输入预览**：波形只在录音中出现。选错设备要等到录了才发现——这一点由
  "录了 3 秒还没检测到输入就提醒"部分补偿，但不是预览。
- **拔 USB 麦克风只有代码审查，没有实测**（`EndReason::RecorderFailed` 路径）。
- **断电恢复未实测**。只验证了"flush 之后文件可读"。
- **设备 ID 稳定性依赖后端**。`DeviceInfo.id_is_stable` 为 false 时，前端只能按名字和
  顺序辅助匹配，重启后不保证同一设备。

---

## 11. 相关文档

- `recording-phase0-report.md` — Phase 0 的完整技术验证过程（依赖调研、Handy API 实测）
- `recording-phase4-5.md` — 恢复设计与 90 分钟长跑数据
- `recording-manual-tests.md` — 真机测试清单
- `data-contracts.md` — 数据契约（本模块未改变契约）

---

## 12. 模型迁移入口（同批次，非录音）

任务书 §6.2 要求 `migrate_models_to_shared()` 不能继续作为没有用户入口的孤立函数。
补上了入口，同时修掉了迁移路径上一处会丢数据的问题。

### 12.1 原来的问题

`migrate_models_to_shared` 的注释写着「校验用现有的 `verify_installed`（逐个文件的
sha256）」，但代码只检查目标目录**存不存在**：

```rust
for id in MODEL_NAMES {
    if source.join(id).is_dir() && !shared.join(id).is_dir() { return Err(...) }
}
```

于是磁盘满导致某个 `.bin` 只拷了一半时，目录是存在的 → 校验"通过" → **删掉源目录**。
用户的 14.5 GB 模型没了，只剩一个截断的副本。这是这条路径上最贵的失败模式。

而 `verify_installed` 本来也不适用于这个场景：它需要下载器生成的 `Manifest`，
用户手放的模型没有清单。

### 12.2 现在

- `preview_model_migration()` 只读地算出文件数、字节数、目标盘剩余空间、能否迁移。
  空间用 `GetDiskFreeSpaceExW` 取（手写 FFI，不加依赖），拿不到就返回 `None`——
  「不知道」不等于「够」。
- `verify_copy()` 在复制后逐个文件比对**相对路径与大小**。不比内容哈希：`fs::copy`
  要么完整要么报错，真正的失败是截断和缺文件，两者都被大小比对抓住；而把这 14.5 GB
  再读一遍算 sha256 要好几分钟，§12 明确要求不重复计算未变化的哈希。
- 校验失败**不删源**，错误信息带上是哪个文件。
- 命令 `preview_models_migration` / `migrate_models`，库根由后端自己取
  （`Store.root`），不接受前端传路径——否则那是一个任意路径探测原语。
- 界面在「设置 → 模型和资源中心 → 模型库位置」：先给数字，再给「开始搬迁」。

### 12.3 未验证

**这个迁移入口的界面没有目视验证。** 应用的默认窗口高 1247px 而屏幕只有 1080px，
「设置」在侧边栏最底部、落在屏幕外；把窗口移到屏幕外之后鼠标和键盘输入会被别的窗口
抢走。Rust 侧有 4 条测试覆盖（预览数字、双方都有模型时拒绝、截断被捕获、目录树列出），
前端 `tsc --noEmit` 与 `vite build` 通过，但**没有在真实窗口里点过一次**。

要验证：把窗口高度调到 900 以下，或在 1440p 屏幕上跑。
