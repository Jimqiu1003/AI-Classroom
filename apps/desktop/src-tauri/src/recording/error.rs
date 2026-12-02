//! 录音模块的对外错误类型。
//!
//! 这里刻意不 `impl From<handy_recorder::Error>` 之外的东西往外泄露：采集层的库是
//! 0.1.x，错误形状可能变。上层只看到这里的几种情况。
//!
//! # 为什么没有 `DeviceLost` / `DroppedAudio`
//!
//! 这两个曾经存在，但从来没有被构造过——设备丢失和缓冲溢出的真实路径不走错误类型，
//! 它们在 `stop()` 里汇总成 `StopResult.warning` 与 `manifest.interrupted_reason`，
//! 因为那两种情况下**录音是成功的**，只是不完整。用 `Err` 表达会让调用方把一份
//! 可恢复的音频当成失败扔掉。

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordingError {
    /// 已经在录了。任务书要求：任意时刻最多一个活动会话。
    AlreadyRecording,
    /// 没有在录。
    NotRecording,
    /// 设备不可用：没权限、被占用、拔掉了。**发生在开始采集之前**。
    DeviceUnavailable(String),
    /// 写文件失败。磁盘满、权限、路径不可写。
    WriteFailed(String),
    /// 会话不存在或已被清理。
    UnknownSession(String),
    /// 其他。
    Other(String),
}

impl fmt::Display for RecordingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRecording => write!(f, "已经在录音"),
            Self::NotRecording => write!(f, "当前没有录音"),
            Self::DeviceUnavailable(reason) => write!(f, "麦克风不可用：{reason}"),
            Self::WriteFailed(reason) => write!(f, "写入录音文件失败：{reason}"),
            Self::UnknownSession(id) => write!(f, "找不到录音会话 {id}"),
            Self::Other(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for RecordingError {}

pub type Result<T> = std::result::Result<T, RecordingError>;
