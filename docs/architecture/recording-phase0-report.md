# 原生录音 Phase 0：技术验证报告

**日期**：2026-11-30
**环境**：Windows 11 x64 · rustc 1.100.0 · WASAPI
**结论**：**Handy Recorder 通过，采用它作为采集层。不使用 CPAL 直连。**

---

## 1. 选型核实

任务书说 Handy Recorder「使用 `handy-cpal 0.18.2` 临时分支」。实际查证后需要更正一处：

```
handy-cpal = "0.18.2"   # crates.io 上有发布版，不是仅 git 分支
```

它的描述是 *"cpal 0.18.2 with a PulseAudio record-stream fix (RustAudio/cpal#1387). Temporary; use cpal once it …"*。

**这个补丁只影响 PulseAudio，也就是 Linux。Windows 走 WASAPI，不受它影响。** 而且官方 `cpal` 当前稳定版同样是 0.18.2。

所以「临时分支」这个顾虑在 Windows 上不成立。真正需要评估的是 Handy Recorder 自己（0.1.1，MIT，rust-version 1.88）。

## 2. 验证结果

| 项 | 结果 |
|---|---|
| 编译（Windows x64, release） | 通过 |
| 麦克风权限 | `Granted` |
| 设备枚举 | 1 个：`麦克风阵列 (Realtek(R) Audio)` |
| 后端 | `WASAPI` |
| `id_is_stable` | `true`（跨重启可识别） |
| 原生格式 | 48000 Hz / 2 ch |
| 分块大小 | 480 帧（10 ms） |
| 12 秒录制 | 结束原因 `StopCalled`，库内丢帧 **0** |
| 我方 ring buffer 溢出 | **false** |
| WAV 回读 | 1153920 样本 / 期望 1152000 = **1.002** |
| 真实音频 | 前 20 万样本中 159335 非零 |
| checkpoint flush | 12 秒内 2 次，文件始终可读 |

## 3. API 实况

猜的和实际差得比较多，记录在这里省得重新摸索。

```rust
// 设备
pub struct InputDevice {
    pub id: String,          // 传给 RecorderConfig::device
    pub name: String,
    pub occurrence: u32,     // 同名设备的序号
    pub backend: String,     // "WASAPI"
    pub is_default: bool,
    pub id_is_stable: bool,  // false 表示 id 跨重启不可靠
}

// 配置
pub struct RecorderConfig {
    pub device: Option<String>,     // None = 系统默认
    pub sample_rate: Option<u32>,   // None = 保持设备原生，不重采样 ✅
    pub channels: Channels,         // All | MixToMono | Only(u16)
    pub frames_per_chunk: Option<usize>,  // None ≈ 10ms
    pub take_headset: bool,         // macOS only
}

// 打开后拿到的实际格式
pub struct RecorderInfo {
    pub device: InputDevice,
    pub device_format: Format,  // 设备原生
    pub format: Format,         // sink 收到的（我们保持一致）
    pub frames_per_chunk: usize,
}

// 采集回调
pub struct AudioChunk<'a> {
    pub samples: &'a [f32],   // ⚠ f32，不是 i16
    pub sample_rate: u32,
    pub channels: u16,
    pub valid_frames: usize,  // ⚠ 有效帧数，见下面坑 1
}

// 停止
pub struct Stopped<S> {
    pub sink: S,
    pub end_reason: EndReason,   // StopCalled | RecorderFailed(Error) | SinkPanicked(String)
    pub dropped_frames: u64,     // ⚠ 库自己统计的丢帧
}
```

`Sink` 只有一个方法，在采集线程上被调用：

```rust
fn process_chunk(&mut self, chunk: AudioChunk<'_>);
```

## 4. 两个必须记住的坑

### 坑 1：`AudioChunk` 的最后一块带零填充

`samples.len()` **始终**等于 `frames_per_chunk * channels`，但真正录到的只有 `valid_frames * channels`。最后一块的尾巴是补零。

直接把 `chunk.samples` 全写进 WAV 的后果：

- 文件比实际时长长
- 累计样本数可能不是声道数的整数倍
- `hound` 的 `finalize()` 会拒绝，报 `UnfinishedSample`

**必须** `&chunk.samples[..chunk.valid_frames * chunk.channels as usize]`。

### 坑 2：hound 的 `flush()` 也会检查帧对齐

`hound::WavWriter::update_header` 里有：

```rust
if (data_bytes_written / bytes_per_sample) % channels != 0 {
    return Err(Error::UnfinishedSample);
}
```

而 `flush()` **内部会调 `update_header`**。

所以逐个 `write_sample` 时，任何一次 flush 都可能落在**半帧**上（比如立体声只写了一路），直接返回错误。

**这不是偶发**：flush 周期一到就必炸。而 flush 正是检查点机制本身。

**修法**：只在帧边界 flush：

```rust
if written % channels as u64 == 0 && last.elapsed() >= CHECKPOINT_INTERVAL {
    wav.flush()?;
}
```

**验证**：12 秒录制跨 2 次 flush，无错误；而修复前 5 秒录制（正好跨第一次 flush）必失败、3 秒（不跨）必成功——这个规律本身就是证据。

## 5. 双缓冲的实际效果

我的 sink 只做一件事：把样本 push 进 `rtrb` 环。写线程从环里取、写 WAV。

12 秒录制期间：

```
库内丢帧 0
我方缓冲溢出 false
sink 见到 1153920 样本
```

**说明磁盘 I/O 没有阻塞采集**。这验证了任务书「音频回调不执行磁盘 I/O」的设计可行。

`Stopped.dropped_frames` 是**库内部**的环（它自己的缓冲），我这层 rtrb 是第二层。两层都能报告溢出，是双保险。

## 6. 没有验证到的

| 项 | 原因 |
|---|---|
| 90 分钟连续录制 | 时间成本；留到 Phase 5 |
| 设备断开（拔 USB 麦克风） | 需要物理操作；`EndReason::RecorderFailed` 路径未实测 |
| 断电恢复 | 需要强制断电；只验证了 flush 后文件可读 |
| 多设备枚举 | 本机只有 1 个麦克风 |
| 蓝牙耳麦 | 本机未连接 |
| `id_is_stable = false` 的设备 | 本机设备是 true |

这些需要在 Phase 4/5 补。

## 7. 决定

**采用 Handy Recorder 0.1.1 作为采集后端**，理由：

1. 它替我们处理了设备枚举、格式协商、重采样、设备丢失检测、缓冲统计——这些自己用 CPAL 写要几百行且容易错
2. `Sink` 的单一接口正好对应「采集线程只做入队」的设计
3. `Stopped.dropped_frames` 与 `EndReason` 直接满足任务书「溢出必须被发现」「设备断开要能处理」
4. Windows 上的风险（`handy-cpal` 是 Linux 补丁）不存在

**风险与对策**：

- 版本 0.1.1，API 可能变。**把它的类型包在我们自己的 `recording::capture` 里**，不把 `handy_recorder::*` 泄露到命令层。将来换实现只改那一层。
- 没有 `write_samples` 批量 API，只能逐个写。hound 内部有缓冲，实测 CPU 不是瓶颈。

**不使用 `test-backend` feature**：它存在，但 Phase 1 的单元测试用假 sink 覆盖缓冲/状态机逻辑更直接，真设备路径由 Phase 5 的真机测试覆盖。
