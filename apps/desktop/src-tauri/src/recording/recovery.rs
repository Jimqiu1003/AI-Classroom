//! 恢复：从磁盘上真实存在的东西推断"还能救回多少"。
//!
//! 任务书 §8.4 要求检查 Manifest、WAV 文件头、有效采样数据，并**计算可恢复时长**。
//! 关键在最后一条：**不能信清单**。
//!
//! 清单是每 5 秒写一次的操作日志，进程被杀时它可能比文件新（记着 12 分钟，文件
//! 只有 11 分 58 秒），也可能比文件旧（清单写失败）。用户需要知道的是**文件里真有
//! 多少音频**，所以时长一律从 WAV 头算。
//!
//! 另一个必须处理的现实：`flush()` 保证的是"最后一次成功 flush 之前的部分可读"，
//! 之后可能还有半截数据。这种文件 `hound` 读得出来但长度会短于清单——那不算损坏，
//! 就是上游说的那个语义。

use super::error::{RecordingError, Result};
use super::session::{self, Manifest, State};
use std::path::{Path, PathBuf};

/// 磁盘上实际有多少音频。
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct RecoveredAudio {
    pub duration_seconds: f64,
    pub byte_size: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
}

/// 一条可恢复的录音：清单 + 文件的真实情况。
#[derive(Debug, Clone, serde::Serialize)]
pub struct Recoverable {
    pub manifest: Manifest,
    /// 文件读得出来才有。为 None 表示文件坏了或不见了。
    pub audio: Option<RecoveredAudio>,
    /// 阻碍恢复或需要提醒用户的问题。有值不代表不能救，说明要谨慎。
    pub problem: Option<String>,
    /// 音频在暂存目录里的绝对路径，给"查看文件"用。
    pub path: String,
}

impl Recoverable {
    /// 能不能一键保存成课堂。
    ///
    /// 只要文件里还有音频就算能——哪怕清单说它不完整。用户按下去之后导入的是
    /// 磁盘上真实存在的部分，不是清单里声称的部分。
    #[allow(dead_code)] // 生产代码靠 `audio` 与 `problem` 判断，这条供测试与将来复用
    pub fn can_save(&self) -> bool {
        self.audio.as_ref().is_some_and(|audio| audio.frames > 0)
    }
}

/// 读 WAV 头，算出真实时长。
///
/// 只读头，不限入整个文件——90 分钟的文件有 1 GB，扫描时不该全部载入。
fn inspect_wav(path: &Path) -> Result<RecoveredAudio> {
    let reader = hound::WavReader::open(path)
        .map_err(|e| RecordingError::WriteFailed(format!("录音文件无法读取：{e}")))?;
    let spec = reader.spec();
    let samples = reader.len() as u64;
    let channels = spec.channels.max(1) as u64;
    let frames = samples / channels;
    let byte_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    Ok(RecoveredAudio {
        duration_seconds: frames as f64 / spec.sample_rate.max(1) as f64,
        byte_size,
        sample_rate: spec.sample_rate,
        channels: spec.channels,
        frames,
    })
}

/// 扫描暂存目录，对每一条清单核对它对应的文件。
///
/// 任务书要求：**不自动删除、不自动导入**。这个函数只读，不改任何东西——
/// 连"把清单状态改成 Interrupted"都只发生在返回的对象里，磁盘上保持原样。
pub fn scan(data_root: &Path) -> Vec<Recoverable> {
    let manifests = session::scan_recoverable(data_root);
    manifests
        .into_iter()
        .map(|manifest| {
            let path = session::audio_path(data_root, &manifest);
            let (audio, problem) = diagnose(&manifest, &path);
            Recoverable {
                manifest,
                audio,
                problem,
                path: path.to_string_lossy().to_string(),
            }
        })
        .collect()
}

fn diagnose(manifest: &Manifest, path: &Path) -> (Option<RecoveredAudio>, Option<String>) {
    if !path.is_file() {
        return (
            None,
            Some(format!(
                "音频文件不在：{}。只剩清单，无法恢复。",
                path.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "?".into())
            )),
        );
    }

    match inspect_wav(path) {
        Ok(audio) if audio.frames == 0 => (
            Some(audio),
            Some("文件里没有任何音频（0 帧）。可能是刚开始录就被中断了。".into()),
        ),
        Ok(audio) => {
            // 清单记的帧数比文件里多，说明最后一次 flush 之后还有数据没落盘。
            // 这不是损坏——按 flush 的语义，文件里那部分就是全部能救的。
            let shortfall = manifest.captured_frames.saturating_sub(audio.frames);
            let tolerance = audio.sample_rate as u64 / 2; // 半秒
            let problem = if shortfall > tolerance {
                Some(format!(
                    "清单记着 {} 秒，文件里只有 {} 秒。最后 {} 秒没能落盘。",
                    manifest.captured_frames / audio.sample_rate.max(1) as u64,
                    audio.frames / audio.sample_rate.max(1) as u64,
                    shortfall / audio.sample_rate.max(1) as u64,
                ))
            } else if manifest.dropped_frames > 0 {
                Some(format!(
                    "录音期间有 {} 帧未能写入，这段音频不完整。",
                    manifest.dropped_frames
                ))
            } else if manifest.status == State::Interrupted {
                manifest.interrupted_reason.clone()
            } else {
                None
            };
            (Some(audio), problem)
        }
        Err(error) => (None, Some(error.to_string())),
    }
}

/// 准备导入：把文件改成正式扩展名并给出一份可用的清单。
///
/// 恢复和正常停止的区别在于**信任来源**：正常停止时清单是刚写的，恢复时清单可能
/// 落后于文件。所以这里用文件里的真实帧数覆盖清单，再交给导入。
///
/// 已经叫 `.wav` 的文件不重复改名——幂等，用户点两次不会出错。
pub fn prepare_for_import(data_root: &Path, session_id: &str) -> Result<PathBuf> {
    let mut manifest = session::load_manifest(data_root, session_id)?;
    let current = session::audio_path(data_root, &manifest);

    if !current.is_file() {
        return Err(RecordingError::UnknownSession(format!(
            "{session_id} 的音频文件不存在"
        )));
    }

    let audio = inspect_wav(&current)?;
    if audio.frames == 0 {
        return Err(RecordingError::Other(
            "文件里没有任何音频，无法保存".into(),
        ));
    }

    // 以文件为准修正清单。
    manifest.captured_frames = audio.frames;
    manifest.sample_rate = audio.sample_rate;
    manifest.channels = audio.channels;

    let target = if current.extension().and_then(|e| e.to_str()) == Some("wav") {
        current
    } else {
        // 同 `stop()`：`with_extension("wav")` 会把 `{id}.wav.partial` 变成
        // `{id}.wav.wav`，因为 `.partial` 才是它眼里的扩展名。
        let published = current.with_file_name(format!("{}.wav", manifest.session_id));
        std::fs::rename(&current, &published)
            .map_err(|e| RecordingError::WriteFailed(format!("改名失败：{e}")))?;
        manifest.audio_file = published
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| manifest.audio_file.clone());
        published
    };

    manifest.status = State::Validating;
    session::save_manifest(data_root, &manifest)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::session;

    fn root() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rec-recover-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 造一个 WAV 并把清单写好。
    fn seed(root: &Path, frames: u64, manifest_frames: u64, partial: bool) -> Manifest {
        let id = uuid::Uuid::new_v4().to_string();
        let mut manifest = Manifest::new(
            id,
            "AP Calculus".into(),
            "Recover test".into(),
            "2026-11-30".into(),
            "麦克风".into(),
            None,
            48000,
            2,
        );
        manifest.status = State::Recording;
        manifest.captured_frames = manifest_frames;
        if partial {
            manifest.audio_file = format!("{}.wav.partial", manifest.session_id);
        } else {
            manifest.audio_file = format!("{}.wav", manifest.session_id);
        }

        std::fs::create_dir_all(session::staging_dir(root)).unwrap();
        let path = session::audio_path(root, &manifest);
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for _ in 0..frames * 2 {
            writer.write_sample(100i16).unwrap();
        }
        writer.finalize().unwrap();
        session::save_manifest(root, &manifest).unwrap();
        manifest
    }

    /// 时长必须从文件算，不能照抄清单。
    #[test]
    fn the_duration_comes_from_the_file_not_the_manifest() {
        let base = root();
        // 清单说 120 秒，文件里只有 6 秒。
        seed(&base, 48000 * 6, 48000 * 120, true);

        let found = scan(&base);
        assert_eq!(found.len(), 1);
        let audio = found[0].audio.expect("文件可读");
        assert!((audio.duration_seconds - 6.0).abs() < 0.01, "应当报 6 秒");
        // 而且要说清楚差距。
        let problem = found[0].problem.as_deref().unwrap_or("");
        assert!(problem.contains("清单"), "应当点出清单与文件不符：{problem}");
        std::fs::remove_dir_all(&base).ok();
    }

    /// 差距在半秒以内属于 flush 粒度，不该报"文件短了"。
    ///
    /// 注意这里不能断言 `problem.is_none()`：被杀的会话本来就会带一条
    /// "应用在上次录音过程中退出"的说明，那是**应该**有的。要断言的是它不会
    /// 额外指控文件与清单不符。
    #[test]
    fn a_sub_second_shortfall_is_not_reported_as_data_loss() {
        let base = root();
        seed(&base, 48000 * 10, 48000 * 10 + 100, true);
        let found = scan(&base);
        let problem = found[0].problem.as_deref().unwrap_or("");
        assert!(
            !problem.contains("清单"),
            "半秒以内的差距不该被说成清单不符：{problem:?}"
        );
        assert!(
            problem.contains("退出"),
            "但应当说明是上次退出导致的中断：{problem:?}"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    /// 只剩清单、没有文件：能报出来，但不能说"可保存"。
    #[test]
    fn a_missing_audio_file_is_reported_as_unrecoverable() {
        let base = root();
        let manifest = seed(&base, 48000, 48000, true);
        std::fs::remove_file(session::audio_path(&base, &manifest)).unwrap();

        let found = scan(&base);
        assert_eq!(found.len(), 1);
        assert!(found[0].audio.is_none());
        assert!(!found[0].can_save());
        assert!(found[0].problem.as_deref().unwrap_or("").contains("不在"));
        std::fs::remove_dir_all(&base).ok();
    }

    /// 0 帧的文件不能当可恢复——保存它只会造出一节空课堂。
    #[test]
    fn an_empty_file_is_not_offered_for_saving() {
        let base = root();
        seed(&base, 0, 0, true);
        let found = scan(&base);
        assert!(found[0].audio.is_some(), "文件本身是可读的 WAV");
        assert!(!found[0].can_save(), "但没有音频就不该给保存按钮");
        std::fs::remove_dir_all(&base).ok();
    }

    /// 准备导入：改成 .wav、修正清单、状态变 Validating。
    #[test]
    fn preparing_publishes_the_file_and_corrects_the_manifest() {
        let base = root();
        let manifest = seed(&base, 48000 * 5, 48000 * 90, true);

        let published = prepare_for_import(&base, &manifest.session_id).expect("准备");
        assert_eq!(published.extension().and_then(|e| e.to_str()), Some("wav"));

        let reloaded = session::load_manifest(&base, &manifest.session_id).unwrap();
        assert_eq!(reloaded.captured_frames, 48000 * 5, "应当以文件为准");
        assert_eq!(reloaded.status, State::Validating);
        assert!(reloaded.audio_file.ends_with(".wav"));
        std::fs::remove_dir_all(&base).ok();
    }

    /// 准备导入要幂等：已经叫 .wav 的不会报错，用户点两次没问题。
    #[test]
    fn preparing_twice_is_harmless() {
        let base = root();
        let manifest = seed(&base, 48000 * 2, 48000 * 2, false);
        let first = prepare_for_import(&base, &manifest.session_id).expect("第一次");
        let second = prepare_for_import(&base, &manifest.session_id).expect("第二次");
        assert_eq!(first, second);
        std::fs::remove_dir_all(&base).ok();
    }
    /// 拿一份手工构造的真实场景跑一遍，确认三种矛盾的诊断都对。
    ///
    /// 目录由外部脚本生成（正常中断 / 清单比文件新 / 只剩清单），所以这条
    /// 测试在目录不存在时跳过——它不是 CI 的常规项，是排查时的手检工具。
    #[test]
    fn the_three_contradictions_are_all_diagnosed() {
        let demo = std::env::temp_dir().join("rec-recovery-demo");
        if !demo.is_dir() {
            eprintln!("跳过：{demo:?} 不存在");
            return;
        }
        let found = scan(&demo);
        eprintln!("扫描到 {} 条", found.len());
        for item in &found {
            eprintln!(
                "  {:28} audio={:?} can_save={} problem={:?}",
                item.manifest.title,
                item.audio.map(|a| format!("{:.1}s", a.duration_seconds)),
                item.can_save(),
                item.problem
            );
        }
        assert_eq!(found.len(), 3, "应当扫到三条");
        // 第一条：文件与清单一致，能保存。
        let ok = found.iter().find(|f| f.manifest.title.contains("Unit 3")).unwrap();
        assert!(ok.can_save(), "正常中断那条应当可保存");
        // 第二条：清单说 30 秒，文件 20 秒，要报出来。
        let gap = found.iter().find(|f| f.manifest.title.contains("不一致")).unwrap();
        assert!(gap.can_save(), "有音频就还能救");
        assert!(
            gap.problem.as_deref().unwrap_or("").contains("清单"),
            "应当点出清单与文件不符：{:?}",
            gap.problem
        );
        // 第三条：只剩清单。
        let lost = found.iter().find(|f| f.manifest.title.contains("丢失")).unwrap();
        assert!(!lost.can_save(), "没有文件就不该给保存按钮");
        assert!(lost.problem.as_deref().unwrap_or("").contains("不在"));
    }

    ///
    /// `with_extension("wav")` 作用在 `{id}.wav.partial` 上只会替换 `.partial`，
    /// 得到 `{id}.wav.wav`。导入仍然能过（最后一个扩展名还是 wav），所以这个错
    /// 不会被 import 的测试抓到——只有看一眼文件名才发现。
    #[test]
    fn publishing_strips_the_partial_suffix_completely() {
        let base = root();
        let mut manifest = session::Manifest::new(
            "abc-123".into(),
            "AP".into(),
            "Lecture".into(),
            "2026-11-30".into(),
            "Mic".into(),
            None,
            48000,
            2,
        );
        manifest.status = State::Interrupted;
        session::save_manifest(&base, &manifest).unwrap();
        // 造一个单声道 1 秒的合法 WAV 放在 `.partial` 位置上。
        let partial = session::audio_path(&base, &manifest);
        {
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: 48000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut wav = hound::WavWriter::create(&partial, spec).unwrap();
            for _ in 0..48000 {
                wav.write_sample(0i16).unwrap();
            }
            wav.finalize().unwrap();
        }

        let published = prepare_for_import(&base, "abc-123").expect("准备成功");
        assert_eq!(
            published.file_name().unwrap().to_string_lossy(),
            "abc-123.wav",
            "文件名不该出现双重扩展名"
        );
        assert!(published.is_file());
        assert!(!partial.exists(), "原来的 .partial 应当已被改名");

        let after = session::load_manifest(&base, "abc-123").unwrap();
        assert_eq!(after.audio_file, "abc-123.wav");
        std::fs::remove_dir_all(&base).ok();
    }
}
