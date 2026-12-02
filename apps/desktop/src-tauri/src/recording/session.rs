//! 录音会话：状态机与 Manifest。
//!
//! Manifest 是**恢复用的操作日志**，不是正式数据。正式课堂与 Asset 都在 SQLite 里，
//! 录音结束导入之后 Manifest 就该被清掉。它的唯一职责是：应用崩了之后，下一条命还能
//! 知道「上次录到哪、属于哪个课堂、用什么参数」。

use super::error::{RecordingError, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 任务书第 7 节的状态机。
///
/// 只有 `Recording` 能接受停止；只有 `Interrupted` 能接受恢复或丢弃。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Idle,
    Preparing,
    Recording,
    Finalizing,
    Validating,
    Importing,
    Completed,
    /// 设备丢失、崩溃、写入错误——中断了，但可能有可恢复的音频。
    Interrupted,
}

impl State {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Preparing | Self::Recording | Self::Finalizing)
    }

    /// 这个状态下磁盘上的音频是否可能仍然有用。
    ///
    /// 当前没有调用点：`scan` 直接按 `Recording`/`Preparing` 筛。保留是因为它
    /// 表达的是状态机的性质，而不是某处的实现细节。
    #[allow(dead_code)]
    pub fn may_hold_audio(self) -> bool {
        matches!(
            self,
            Self::Recording | Self::Finalizing | Self::Interrupted | Self::Validating
        )
    }
}

/// 录音暂存目录下的 Manifest。文件名 `{session_id}.json`。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    /// 版本号。将来加字段时靠它区分。
    pub schema_version: u32,
    pub session_id: String,
    pub status: State,
    /// 归属的课程与标题。导入时直接用作 `import_files` 的 course / title。
    pub course: String,
    pub title: String,
    /// `YYYY-MM-DD`。与现有课堂的日期格式一致。
    pub date: String,
    pub device_name: String,
    /// 设备 id。`id_is_stable` 为 false 时只用于展示，恢复时不能靠它重开。
    pub device_id: Option<String>,
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    /// 采集到的帧数。
    pub captured_frames: u64,
    /// 因为缓冲满丢掉的帧数。非零意味着文件不完整。
    pub dropped_frames: u64,
    /// **相对**暂存目录的音频文件名。不允许绝对路径——不信任外部输入。
    pub audio_file: String,
    pub started_at: String,
    pub last_checkpoint_at: Option<String>,
    /// 中断原因，恢复界面展示用。
    pub interrupted_reason: Option<String>,
}

pub const MANIFEST_VERSION: u32 = 1;

impl Manifest {
    pub fn new(
        session_id: String,
        course: String,
        title: String,
        date: String,
        device_name: String,
        device_id: Option<String>,
        sample_rate: u32,
        channels: u16,
    ) -> Self {
        Self {
            schema_version: MANIFEST_VERSION,
            session_id: session_id.clone(),
            status: State::Preparing,
            course,
            title,
            date,
            device_name,
            device_id,
            sample_rate,
            channels,
            bits_per_sample: 16,
            captured_frames: 0,
            dropped_frames: 0,
            audio_file: format!("{session_id}.wav.partial"),
            started_at: now(),
            last_checkpoint_at: None,
            interrupted_reason: None,
        }
    }

    /// 已录时长，秒。用于恢复界面显示"可恢复 47 分钟"。
    pub fn duration_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            return 0.0;
        }
        self.captured_frames as f64 / self.sample_rate as f64
    }

    /// 这份录音是否可以当作完整结果导入。
    ///
    /// 丢帧过的录音**不能**——任务书明确要求「不允许把存在丢帧的录音显示为完整成功」。
    #[allow(dead_code)]
    pub fn is_complete(&self) -> bool {
        self.dropped_frames == 0 && self.captured_frames > 0
    }
}

/// 暂存目录：`<数据根>/recording-staging/`。
///
/// **不与 `classroom-storage` 的 `staging/` 共用**。那个目录有自己的恢复逻辑，
/// 混进来会让两套机制互相把对方的临时文件当成自己的。
pub fn staging_dir(data_root: &Path) -> PathBuf {
    data_root.join("recording-staging")
}

pub fn manifest_path(data_root: &Path, session_id: &str) -> PathBuf {
    staging_dir(data_root).join(format!("{session_id}.json"))
}

pub fn audio_path(data_root: &Path, manifest: &Manifest) -> PathBuf {
    staging_dir(data_root).join(&manifest.audio_file)
}

/// 原子写：先写 `.tmp` 再改名。
///
/// 录音过程中每 5 秒写一次，断电时可能正好写到一半。直接覆盖会让 Manifest 变成
/// 半截 JSON，恢复逻辑就读不出来——那是唯一能救命的东西。
pub fn save_manifest(data_root: &Path, manifest: &Manifest) -> Result<()> {
    let dir = staging_dir(data_root);
    std::fs::create_dir_all(&dir)
        .map_err(|e| RecordingError::WriteFailed(format!("创建暂存目录失败：{e}")))?;
    let target = manifest_path(data_root, &manifest.session_id);
    let temporary = target.with_extension("json.tmp");

    let text = serde_json::to_string_pretty(manifest)
        .map_err(|e| RecordingError::Other(format!("Manifest 序列化失败：{e}")))?;
    std::fs::write(&temporary, text)
        .map_err(|e| RecordingError::WriteFailed(format!("写 Manifest 失败：{e}")))?;
    std::fs::rename(&temporary, &target)
        .map_err(|e| RecordingError::WriteFailed(format!("提交 Manifest 失败：{e}")))?;
    Ok(())
}

pub fn load_manifest(data_root: &Path, session_id: &str) -> Result<Manifest> {
    let path = manifest_path(data_root, session_id);
    let text = std::fs::read_to_string(&path)
        .map_err(|_| RecordingError::UnknownSession(session_id.to_owned()))?;
    let manifest: Manifest = serde_json::from_str(&text)
        .map_err(|e| RecordingError::Other(format!("Manifest 损坏：{e}")))?;
    if manifest.schema_version > MANIFEST_VERSION {
        return Err(RecordingError::Other(format!(
            "录音清单版本 {} 高于本程序支持的 {MANIFEST_VERSION}",
            manifest.schema_version
        )));
    }
    Ok(manifest)
}

/// 扫描暂存目录，找出可以恢复的会话。
///
/// 任务书要求：发现未完成的录音**不自动删除、不自动导入**，只报告给用户。
pub fn scan_recoverable(data_root: &Path) -> Vec<Manifest> {
    let dir = staging_dir(data_root);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Ok(mut manifest) = load_manifest(data_root, id) {
            // 上次是"正在录"，说明进程是被杀掉的，不是正常停止。
            if manifest.status == State::Recording || manifest.status == State::Preparing {
                manifest.status = State::Interrupted;
                manifest
                    .interrupted_reason
                    .get_or_insert_with(|| "应用在上次录音过程中退出".to_owned());
            }
            found.push(manifest);
        }
    }
    found
}

fn now() -> String {
    // 不引时间库：只需要一个能排序、能看的字符串。
    // 用 UTC 秒 + 说明，避免本地时区在跨时区机器上产生歧义。
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rec-session-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn manifest() -> Manifest {
        Manifest::new(
            "s1".into(),
            "AP Calculus".into(),
            "Unit 3".into(),
            "2026-11-30".into(),
            "麦克风".into(),
            Some("dev-1".into()),
            48000,
            2,
        )
    }

    /// Manifest 要能存能读，且字段不丢。
    #[test]
    fn a_manifest_round_trips() {
        let root = temp_root();
        let m = manifest();
        save_manifest(&root, &m).unwrap();
        let back = load_manifest(&root, "s1").unwrap();
        assert_eq!(back.course, "AP Calculus");
        assert_eq!(back.sample_rate, 48000);
        assert_eq!(back.audio_file, "s1.wav.partial");
        std::fs::remove_dir_all(&root).ok();
    }

    /// 写 Manifest 必须原子：不能留下半截 JSON。
    #[test]
    fn saving_leaves_no_temporary_file() {
        let root = temp_root();
        save_manifest(&root, &manifest()).unwrap();
        let leftovers: Vec<_> = std::fs::read_dir(staging_dir(&root))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("tmp"))
            .collect();
        assert!(leftovers.is_empty(), "不应留下 .tmp");
        std::fs::remove_dir_all(&root).ok();
    }

    /// 扫到"正在录"的清单时，标记成 Interrupted——那是被杀掉的进程，不是正常停止。
    #[test]
    fn a_recording_manifest_scans_as_interrupted() {
        let root = temp_root();
        let mut m = manifest();
        m.status = State::Recording;
        save_manifest(&root, &m).unwrap();

        let found = scan_recoverable(&root);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].status, State::Interrupted);
        assert!(found[0].interrupted_reason.is_some());
        // 但不能自己改磁盘上的状态——恢复与否由用户决定。
        assert_eq!(load_manifest(&root, "s1").unwrap().status, State::Recording);
        std::fs::remove_dir_all(&root).ok();
    }

    /// 丢过帧的录音不算完整。任务书要求这种不能显示为成功。
    #[test]
    fn dropped_frames_make_a_recording_incomplete() {
        let mut m = manifest();
        m.captured_frames = 48000;
        assert!(m.is_complete());
        m.dropped_frames = 1;
        assert!(!m.is_complete(), "丢过一帧就不能算完整");
    }

    /// 时长按采样率算，采样率为 0 时不能除零。
    #[test]
    fn duration_survives_a_zero_rate() {
        let mut m = manifest();
        m.captured_frames = 48000 * 60;
        assert!((m.duration_seconds() - 60.0).abs() < 0.001);
        m.sample_rate = 0;
        assert_eq!(m.duration_seconds(), 0.0);
    }

    /// 高版本的清单要拒绝，而不是猜着读。
    #[test]
    fn a_future_manifest_version_is_refused() {
        let root = temp_root();
        let mut m = manifest();
        m.schema_version = MANIFEST_VERSION + 1;
        save_manifest(&root, &m).unwrap();
        assert!(load_manifest(&root, "s1").is_err());
        std::fs::remove_dir_all(&root).ok();
    }
}
