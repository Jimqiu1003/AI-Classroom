//! WAV 写入线程。
//!
//! 职责单一：从环缓冲取 f32、转 16-bit PCM、写盘、每 N 秒落一次检查点。
//!
//! 这里有两个必须守住的不变式，都来自 Phase 0 的实测：
//!
//! 1. **只在帧边界 flush。** `hound` 的 `update_header`（`flush` 会调它）要求
//!    `data_bytes_written / bytes_per_sample` 能被声道数整除。逐个样本写时，
//!    flush 落在半帧上就返回 `UnfinishedSample`——而 flush 正是检查点本身，
//!    所以这不是偶发，是必然。
//! 2. **不把整段音频放进内存。** 90 分钟 48kHz 立体声约 691 MB，放内存里既浪费
//!    又会让"内存不随时长增长"这条验收标准失效。写入是流式的，内存里只有一个
//!    固定大小的环。

use super::error::{RecordingError, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 检查点间隔。任务书建议 5 秒。
pub const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(5);

/// 写线程结束后的统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WriterStats {
    /// 写进文件的样本数（不是帧数）。
    pub samples_written: u64,
    /// 完成的检查点次数。
    pub checkpoints: u64,
    /// 环缓冲在写线程这一侧看到的溢出次数（由 sink 置位，这里只读）。
    pub drain_stalled: bool,
}

/// 与写线程共享的开关。
#[derive(Clone, Default)]
pub struct WriterControl {
    /// 采集已经停了，把环里剩下的写完就收工。
    finished: Arc<AtomicBool>,
    /// 已写帧数，供状态查询与 Manifest 检查点使用。
    frames: Arc<std::sync::atomic::AtomicU64>,
}

impl WriterControl {
    pub fn finish(&self) {
        self.finished.store(true, Ordering::Release);
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }
}

/// 检查点要顺带更新的那条 Manifest。
///
/// 任务书 §5.4 给的检查点顺序是「写完帧 → 更新头 → flush → **更新 Manifest** →
/// 更新进度」。前四步里前三步只有写线程知道，所以它得知道该记在哪。
///
/// 以前这里只有一个没人调用的 `checkpoint_manifest`，于是清单在整个录音过程中
/// 一直是 `captured_frames: 0`。崩溃恢复靠"清单帧数 vs 文件里的帧数"判断丢了多少，
/// 记 0 会让每一次崩溃都被报成"文件比清单长了几分钟"，那条提示就没有意义了。
#[derive(Debug, Clone)]
pub struct CheckpointTarget {
    pub data_root: PathBuf,
    pub session_id: String,
}

/// 启动写线程。
///
/// `consumer` 是 rtrb 的消费端；sink 那边持有生产端。`channels` 与 `sample_rate`
/// 必须和 sink 实际收到的格式一致——不一致会写出声画不同步的文件。
pub fn spawn(
    path: PathBuf,
    sample_rate: u32,
    channels: u16,
    mut consumer: rtrb::Consumer<f32>,
    control: WriterControl,
    checkpoint: Option<CheckpointTarget>,
) -> std::io::Result<std::thread::JoinHandle<Result<WriterStats>>> {
    std::thread::Builder::new().name("recording-writer".into()).spawn(move || {
        write_loop(&path, sample_rate, channels, &mut consumer, &control, checkpoint.as_ref())
    })
}

/// 读一遍清单、只改检查点那两个字段、原子写回。
///
/// 失败不算录音失败：这条记录的价值在于崩溃后能解释清楚发生了什么，而 WAV 本身
/// 已经在同一时刻被 flush 过。写不进去只意味着恢复时少一点线索。
fn write_checkpoint(target: &CheckpointTarget, frames: u64) {
    let Ok(mut manifest) =
        super::session::load_manifest(&target.data_root, &target.session_id)
    else {
        return;
    };
    // 已经被别处推进过状态（用户停止、导入）就别往回写，否则会把 `completed`
    // 覆盖成 `recording`，下次启动又冒出一条"未收尾"。
    if manifest.status != super::session::State::Recording {
        return;
    }
    manifest.captured_frames = frames;
    manifest.last_checkpoint_at = Some(now_iso());
    let _ = super::session::save_manifest(&target.data_root, &manifest);
}

fn write_loop(
    path: &Path,
    sample_rate: u32,
    channels: u16,
    consumer: &mut rtrb::Consumer<f32>,
    control: &WriterControl,
    checkpoint: Option<&CheckpointTarget>,
) -> Result<WriterStats> {
    let spec = hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut wav = hound::WavWriter::create(path, spec)
        .map_err(|e| RecordingError::WriteFailed(format!("创建 WAV 失败：{e}")))?;

    let frame_width = channels as u64;
    let mut samples_written = 0u64;
    let mut checkpoints = 0u64;
    let mut last_checkpoint = Instant::now();
    let mut empty_polls = 0u32;

    loop {
        match consumer.pop() {
            Ok(sample) => {
                empty_polls = 0;
                // f32 → i16。clamp 再乘，避免超过 ±1 的样本绕回成爆音。
                let value = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                wav.write_sample(value)
                    .map_err(|e| RecordingError::WriteFailed(format!("写样本失败：{e}")))?;
                samples_written += 1;
                control
                    .frames
                    .store(samples_written / frame_width.max(1), Ordering::Relaxed);

                // 只在帧边界 checkpoint。见文件头注释。
                if samples_written % frame_width == 0 && last_checkpoint.elapsed() >= CHECKPOINT_INTERVAL
                {
                    wav.flush()
                        .map_err(|e| RecordingError::WriteFailed(format!("检查点失败：{e}")))?;
                    checkpoints += 1;
                    last_checkpoint = Instant::now();
                    // flush 之后才更新清单。反过来会让清单先声称"写到这里了"，
                    // 而磁盘上其实还没有——顺序就是语义。
                    if let Some(target) = checkpoint {
                        write_checkpoint(target, samples_written / frame_width.max(1));
                    }
                }
            }
            Err(_) => {
                if control.is_finished() {
                    // 采集侧说写完了。再连续读空一小会儿确认真的排干——生产者可能
                    // 刚好在置位之后又塞进最后一块。
                    empty_polls += 1;
                    if empty_polls > 100 {
                        break;
                    }
                } else {
                    empty_polls = 0;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    // finalize 之前把尾巴刷掉。这里 must flush：不 flush 的话 finalize 会自己刷，
    // 但如果此时恰好停在半帧，我们要让错误在**这里**浮现并带上上下文。
    wav.flush()
        .map_err(|e| RecordingError::WriteFailed(format!("收尾 flush 失败：{e}")))?;
    wav.finalize()
        .map_err(|e| RecordingError::WriteFailed(format!("finalize 失败：{e}")))?;

    Ok(WriterStats {
        samples_written,
        checkpoints,
        drain_stalled: false,
    })
}

fn now_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_wav() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rec-writer-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("out.wav")
    }

    /// 写入一批样本，finalize 之后文件必须能被 hound 读回来，且样本数一致。
    #[test]
    fn written_samples_survive_a_round_trip() {
        let path = temp_wav();
        let (producer, consumer) = rtrb::RingBuffer::<f32>::new(8192);
        let control = WriterControl::default();
        let handle = spawn(path.clone(), 48000, 2, consumer, control.clone(), None).unwrap();

        let mut producer = producer;
        for i in 0..4800 {
            // 每声道交替 ±0.25，非零，便于验证内容真的写进去了。
            let v = if i % 2 == 0 { 0.25 } else { -0.25 };
            producer.push(v).unwrap();
        }
        drop(producer);
        control.finish();

        let stats = handle.join().unwrap().expect("写线程应当成功");
        assert_eq!(stats.samples_written, 4800);

        let mut reader = hound::WavReader::open(&path).unwrap();
        assert_eq!(reader.spec().channels, 2);
        assert_eq!(reader.spec().sample_rate, 48000);
        assert_eq!(reader.len(), 4800);
        let first: i16 = reader.samples::<i16>().next().unwrap().unwrap();
        assert!(first > 0, "第一样本应当是被写入的正值");
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    /// **回归测试**：样本数不是声道整数倍时，finalize 必须报错而不是写出坏文件。
    ///
    /// 这条锁的是 Phase 0 踩到的坑——但方向相反：如果谁把"只在帧边界 flush"
    /// 那个条件去掉，写线程会在半帧上 flush 并返回 UnfinishedSample。
    /// 这里直接构造奇数样本，确认库的检查确实生效、我们不会静默通过。
    #[test]
    fn an_odd_sample_count_is_reported_not_swallowed() {
        let path = temp_wav();
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut wav = hound::WavWriter::create(&path, spec).unwrap();
        wav.write_sample(1i16).unwrap(); // 只写立体声的一半
        // 半帧上 flush 必然失败——这正是我们必须在帧边界 flush 的原因。
        assert!(
            wav.flush().is_err(),
            "半帧 flush 必须失败；如果这里通过，说明 hound 的检查变了，\
             写线程的帧边界条件需要重新评估"
        );
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    /// 检查点会产生多个 flush，但文件在每个 flush 之后都应当可读。
    /// 用较短的间隔验证机制本身，不改全局常量。
    #[test]
    fn a_flushed_file_is_readable_before_finalize() {
        let path = temp_wav();
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut wav = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..1000 {
            wav.write_sample((i % 100) as i16).unwrap();
        }
        wav.flush().unwrap();
        // flush 之后、finalize 之前，文件已经是合法 WAV。
        let reader = hound::WavReader::open(&path).expect("flush 之后应当可读");
        assert_eq!(reader.len(), 1000);
        drop(reader);
        wav.finalize().unwrap();
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    /// 内存不随样本数增长：写很多样本，环容量固定，进程不申请等量内存。
    /// 这里用"环能一直推得动"来近似验证——如果写线程读得慢，push 会失败。
    #[test]
    fn the_writer_keeps_draining_a_long_stream() {
        let path = temp_wav();
        let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(4800); // 50ms
        let control = WriterControl::default();
        let handle = spawn(path.clone(), 48000, 1, consumer, control.clone(), None).unwrap();

        // 10 秒的单声道音频，分块推。环很小，写线程跟不上就会 push 失败。
        let total = 480_000usize;
        let mut pushed = 0usize;
        let mut pushes_failed = 0usize;
        while pushed < total {
            match producer.push(0.1f32) {
                Ok(()) => pushed += 1,
                Err(_) => {
                    pushes_failed += 1;
                    std::thread::sleep(Duration::from_millis(1));
                    if pushes_failed > 5000 {
                        panic!("写线程跟不上：环一直满");
                    }
                }
            }
        }
        drop(producer);
        control.finish();
        let stats = handle.join().unwrap().expect("写线程应当成功");
        assert_eq!(stats.samples_written as usize, total);
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }
}

    /// 检查点要真的把帧数写进清单（任务书 §5.4 的第四步）。
    ///
    /// 以前这一步没有调用点，清单在整个录音过程中一直是 `captured_frames: 0`。
    /// 后果不是数据丢失，是**误报**：崩溃恢复拿"清单帧数"和"文件帧数"比，记 0
    /// 会让每一次崩溃都显示"文件比清单长了几十分钟"。
    #[test]
    fn a_checkpoint_records_the_frame_count_in_the_manifest() {
        let dir = std::env::temp_dir().join(format!("rec-writer-cp-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut manifest = crate::recording::session::Manifest::new(
            "s1".into(),
            "AP".into(),
            "Lecture".into(),
            "2026-11-30".into(),
            "Mic".into(),
            None,
            48000,
            2,
        );
        manifest.status = crate::recording::session::State::Recording;
        crate::recording::session::save_manifest(&dir, &manifest).unwrap();

        let target = CheckpointTarget {
            data_root: dir.clone(),
            session_id: "s1".into(),
        };
        write_checkpoint(&target, 480_000);

        let after = crate::recording::session::load_manifest(&dir, "s1").unwrap();
        assert_eq!(after.captured_frames, 480_000, "帧数要落进清单");
        assert!(after.last_checkpoint_at.is_some(), "要记下检查点时间");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 状态已经被推进过就不许往回写。否则停止之后的一次迟到检查点会把
    /// `completed` 改回 `recording`，下次启动又冒出一条"未收尾"。
    #[test]
    fn a_late_checkpoint_does_not_reopen_a_finished_recording() {
        let dir = std::env::temp_dir().join(format!("rec-writer-late-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut manifest = crate::recording::session::Manifest::new(
            "s2".into(),
            "AP".into(),
            "Lecture".into(),
            "2026-11-30".into(),
            "Mic".into(),
            None,
            48000,
            2,
        );
        manifest.status = crate::recording::session::State::Completed;
        crate::recording::session::save_manifest(&dir, &manifest).unwrap();

        let target = CheckpointTarget {
            data_root: dir.clone(),
            session_id: "s2".into(),
        };
        write_checkpoint(&target, 999);

        let after = crate::recording::session::load_manifest(&dir, "s2").unwrap();
        assert_eq!(
            after.status,
            crate::recording::session::State::Completed,
            "已完成的状态不能被检查点改回"
        );
        assert_ne!(after.captured_frames, 999, "也不该写入帧数");

        std::fs::remove_dir_all(&dir).ok();
    }
