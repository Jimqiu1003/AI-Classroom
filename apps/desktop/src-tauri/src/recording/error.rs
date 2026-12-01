//! 录音模块的对外错误类型。
//!
//! 这里刻意不 `impl From<handy_recorder::Error>` 之外的东西往外泄露：采集层的库是
//! 0.1.x，错误形状可能变。上层只看到这里的四种情况。

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordingError {
    /// 已经在录了。任务书要求：任意时刻最多一个活动会话。
    AlreadyRecording,
    /// 没有在录。
    NotRecording,
    /// 设备不可用：没权限、被占用、拔掉了。
    DeviceUnavailable(String),
    /// 采集过程中设备丢了。与 `DeviceUnavailable` 分开，因为这时**已经有一段可恢复的录音**。
    DeviceLost(String),
    /// 写文件失败。磁盘满、权限、路径不可写。
    WriteFailed(String),
    /// 缓冲溢出，音频有丢失。任务书要求这种录音不能显示为完整成功。
    DroppedAudio { frames: u64 },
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
            Self::DeviceLost(reason) => write!(f, "录音中麦克风断开：{reason}"),
            Self::WriteFailed(reason) => write!(f, "写入录音文件失败：{reason}"),
            Self::DroppedAudio { frames } => {
                write!(f, "录音有 {frames} 帧未能写入，文件不完整")
            }
            Self::UnknownSession(id) => write!(f, "找不到录音会话 {id}"),
            Self::Other(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for RecordingError {}

impl RecordingError {
    /// 这次失败之后，磁盘上是否还留着可以恢复的音频。
    ///
    /// 决定 UI 该显示"重试"还是"恢复上一次录音"。
    pub fn leaves_recoverable_audio(&self) -> bool {
        matches!(self, Self::DeviceLost(_) | Self::DroppedAudio { .. })
    }
}

pub type Result<T> = std::result::Result<T, RecordingError>;
