//! 采集层：`handy-recorder` 的唯一接触面。
//!
//! 上层只看到这里的 `DeviceInfo` / `CaptureFormat` / `Capture`，不看到
//! `handy_recorder::*`。那个库是 0.1.x，API 可能变；换实现时只改这一个文件。
//!
//! # Sink 里绝不能做的事
//!
//! `process_chunk` 跑在设备的音频线程上。在里面做磁盘 I/O、加锁、等网络、申请大块内存，
//! 都会直接变成音频丢失。这里只做三件事：
//!
//! 1. 算这一块的电平（纯算术，无分配）
//! 2. 把**有效帧**推进无锁环（`rtrb`）
//! 3. 环满时置一个溢出标志并停下
//!
//! 写盘是 `writer` 线程的事。

use super::error::{RecordingError, Result};
use super::level::{Level, LevelMeter};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

type SinkBox = Box<dyn handy_recorder::Sink>;

/// 设备，用于 UI 展示与选择。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    /// `id` 能否跨重启识别。false 表示"本次可用，重启后不保证"。
    pub id_is_stable: bool,
    pub backend: String,
}

/// 实际采集格式。录音阶段不降采样，所以这与设备原生格式一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct CaptureFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl CaptureFormat {
    /// 这个格式下每秒多少样本（交错后的）。
    pub fn samples_per_second(&self) -> u64 {
        self.sample_rate as u64 * self.channels as u64
    }

    /// 5 秒缓冲需要多少样本槽位。
    ///
    /// 缓冲大小是有意义的取舍：太小会频繁溢出，太大则在写线程卡住时更晚才被发现。
    /// 5 秒既能扛住一次短暂的磁盘抖动，又能在几秒内暴露真正的问题。
    pub fn buffer_samples(&self, seconds: u32) -> usize {
        (self.samples_per_second() * seconds as u64).max(4096) as usize
    }
}

/// 权限状态。Windows 上通常是 `Granted`，但企业策略可能关掉麦克风。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Granted,
    Denied,
    Unknown,
}

pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    let devices = handy_recorder::list_input_devices()
        .map_err(|e| RecordingError::DeviceUnavailable(format!("枚举麦克风失败：{e}")))?;
    Ok(devices
        .into_iter()
        .map(|d| DeviceInfo {
            id: d.id,
            name: d.name,
            is_default: d.is_default,
            id_is_stable: d.id_is_stable,
            backend: d.backend,
        })
        .collect())
}

pub fn permission_status() -> Permission {
    match handy_recorder::permission_status() {
        handy_recorder::Permission::Granted => Permission::Granted,
        handy_recorder::Permission::Denied => Permission::Denied,
        _ => Permission::Unknown,
    }
}

/// 一次采集的共享统计。sink 写，管理器读。
#[derive(Debug, Default)]
pub struct CaptureCounters {
    /// 实际推进环的样本数（已按有效帧截断）。
    pub samples: AtomicU64,
    /// 是否发生过环满。
    pub overflowed: AtomicBool,
}

impl CaptureCounters {
    pub fn samples(&self) -> u64 {
        self.samples.load(Ordering::Relaxed)
    }

    pub fn overflowed(&self) -> bool {
        self.overflowed.load(Ordering::Relaxed)
    }
}

/// 把音频搬进环、顺手算电平。跑在音频线程上。
struct RingSink {
    producer: rtrb::Producer<f32>,
    meter: Arc<LevelMeter>,
    counters: Arc<CaptureCounters>,
}

impl handy_recorder::Sink for RingSink {
    fn process_chunk(&mut self, chunk: handy_recorder::AudioChunk<'_>) {
        // **只取有效帧。** `samples.len()` 恒为 `frames_per_chunk * channels`，
        // 最后一块的尾巴是零填充。把填充写进 WAV 会让文件比实际长，且样本数可能
        // 不是声道数的整数倍——`hound` 的 finalize 会直接拒绝（Phase 0 实测）。
        let real = (chunk.valid_frames * chunk.channels as usize).min(chunk.samples.len());
        let samples = &chunk.samples[..real];

        self.meter.publish(Level::from_samples(samples));

        let mut pushed = 0u64;
        for &s in samples {
            if self.producer.push(s).is_err() {
                // 环满：记录、置位、**停止继续塞**。继续塞只会每个样本都失败，
                // 把计数撑爆而看不出真实规模。
                self.counters.overflowed.store(true, Ordering::Relaxed);
                break;
            }
            pushed += 1;
        }
        self.counters.samples.fetch_add(pushed, Ordering::Relaxed);
    }
}

/// 一个已打开但尚未开始采集的会话。
pub struct Capture {
    recorder: handy_recorder::Recorder<SinkBox>,
    format: CaptureFormat,
    device_name: String,
}

impl Capture {
    /// 打开设备并确定实际格式。**不**开始采集。
    ///
    /// 打开之后才知道真实格式，所以 sink 在这里才构造、才装进 recorder——
    /// 缓冲区大小依赖采样率和声道数，猜一个再改会浪费一次开设备。
    pub fn open(
        device: Option<String>,
        meter: Arc<LevelMeter>,
        counters: Arc<CaptureCounters>,
    ) -> Result<Self> {
        let recorder: handy_recorder::Recorder<SinkBox> =
            handy_recorder::Recorder::open(handy_recorder::RecorderConfig {
                device,
                // None = 保持设备原生采样率，不重采样。
                sample_rate: None,
                channels: handy_recorder::Channels::All,
                frames_per_chunk: None,
                take_headset: false,
            })
            .map_err(|e| RecordingError::DeviceUnavailable(format!("打开麦克风失败：{e}")))?;

        let info = recorder.info();
        let format = CaptureFormat {
            sample_rate: info.format.sample_rate,
            channels: info.format.channels,
        };
        let device_name = info.device.name.clone();

        Ok(Self {
            recorder,
            format,
            device_name,
        })
    }

    pub fn format(&self) -> CaptureFormat {
        self.format
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    /// 开始采集。`producer` 是写线程那一侧的环入口。
    ///
    /// 用 `&self` 而不是 `&mut self`：`Recorder` 的方法都是 `&self`，它内部自己
    /// 管状态。这样调用方不必把 `Capture` 包在 `Mutex` 里才能 start。
    pub fn start(
        &self,
        producer: rtrb::Producer<f32>,
        meter: Arc<LevelMeter>,
        counters: Arc<CaptureCounters>,
    ) -> Result<()> {
        let sink: SinkBox = Box::new(RingSink {
            producer,
            meter,
            counters,
        });
        self.recorder
            .start(sink)
            .map_err(|e| RecordingError::DeviceUnavailable(format!("启动采集失败：{e:?}")))
    }

    /// 停止采集。**这一步之后 sink 不会再被调用**，写线程可以安全收尾。
    pub fn stop(self) -> Result<StopOutcome> {
        let stopped = self
            .recorder
            .stop()
            .map_err(|e| RecordingError::Other(format!("停止采集失败：{e}")))?;

        let (kind, detail) = match stopped.end_reason {
            handy_recorder::EndReason::StopCalled => (StopKind::Requested, None),
            handy_recorder::EndReason::RecorderFailed(error) => {
                (StopKind::DeviceLost, Some(format!("{error}")))
            }
            handy_recorder::EndReason::SinkPanicked(message) => {
                (StopKind::SinkPanicked, Some(message))
            }
        };

        // 库自己统计的是**它内部**环的丢帧；我们这层的溢出由 `CaptureCounters` 报。
        // 两个都要看，任一非零都说明录音不完整。
        let dropped = stopped.dropped_frames;
        let _ = self.recorder.close();
        Ok(StopOutcome {
            kind,
            detail,
            dropped_frames: dropped,
        })
    }
}

/// 停止原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopKind {
    /// 用户点的停止。
    Requested,
    /// 设备丢了（拔线、被独占）。**此时前面的音频通常仍可恢复。**
    DeviceLost,
    /// sink 自己 panic 了。
    SinkPanicked,
}

#[derive(Debug, Clone)]
pub struct StopOutcome {
    pub kind: StopKind,
    pub detail: Option<String>,
    /// 库内环的丢帧数。
    pub dropped_frames: u64,
}

impl StopOutcome {
    /// 这次停止是否按预期结束。否则上层要把会话标成 `Interrupted` 而不是 `Completed`。
    pub fn is_clean(&self) -> bool {
        self.kind == StopKind::Requested && self.dropped_frames == 0
    }
}
