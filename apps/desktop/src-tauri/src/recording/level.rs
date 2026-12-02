//! 输入电平与波形。
//!
//! 前端要「实时显示麦克风输入音量」，而音频快照每秒有几十块。这里的做法是：
//! 采集线程每块算一次，写入共享的原子值；UI 每秒读几次，只读原子值。
//!
//! 不通过 Tauri 事件传每个音频块——那会让 IPC 成为录音链路的一部分，任务书明确
//! 禁止。
//!
//! # 为什么波形不用「推」
//!
//! 波形要 30 帧/秒。如果每个点都 emit 一次事件，前端一旦掉帧，事件就积压，
//! 积压的事件按顺序播放会让波形越滚越快，和真实录音脱节。
//!
//! 所以音频线程只往一个固定容量的环形缓冲里写，前端按自己的节奏**拉**最新窗口。
//! 掉帧就是丢帧，波形永远跟得上现在，不会补播历史。

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// 波形保留多少个时间窗口。
///
/// 一个窗口 30ms，256 个约 7.7 秒。这既是屏幕能铺满的量（1600px / 3px ≈ 533 根，
/// 但只需要铺满可视宽度），也让缓冲大小与录音时长**完全无关**——90 分钟的录音
/// 占用和 10 秒一样。
pub const WAVEFORM_SLOTS: usize = 256;

/// 一个窗口多少毫秒。任务书建议 20–40ms。
pub const WAVEFORM_WINDOW_MS: u64 = 30;

/// 一个块的电平：峰值与 RMS，都是 `0.0..=1.0` 的线性幅度。
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize)]
pub struct Level {
    pub peak: f32,
    pub rms: f32,
}

impl Level {
    /// 从一块交错样本算电平。全零块返回全零，不发散。
    pub fn from_samples(samples: &[f32]) -> Self {
        if samples.is_empty() {
            return Self::default();
        }
        let mut peak = 0.0f32;
        let mut sum_sq = 0.0f64;
        for &s in samples {
            let a = s.abs();
            if a > peak {
                peak = a;
            }
            sum_sq += (s as f64) * (s as f64);
        }
        let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
        Self {
            peak: peak.min(1.0),
            rms: rms.min(1.0),
        }
    }

    /// 转成便于显示的 0..=1000 整数（约 0.1% 分辨率）。
    ///
    /// 用整数是因为它要跨线程共享；浮点原子在 std 里没有稳定 API。
    pub fn to_scaled(self) -> (u32, u32) {
        (
            (self.peak * 1000.0).round() as u32,
            (self.rms * 1000.0).round() as u32,
        )
    }

    pub fn from_scaled(peak: u32, rms: u32) -> Self {
        Self {
            peak: peak as f32 / 1000.0,
            rms: rms as f32 / 1000.0,
        }
    }
}

/// 采集线程与 UI 之间共享的电平。
///
/// 采集线程每秒写几十次，UI 每秒读几次——用 `Relaxed` 就够，这里不需要任何顺序保证，
/// 读到上一块的电平完全可接受。
#[derive(Debug, Default)]
pub struct LevelMeter {
    peak: AtomicU32,
    rms: AtomicU32,
}

impl LevelMeter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn publish(&self, level: Level) {
        let (peak, rms) = level.to_scaled();
        self.peak.store(peak, Ordering::Relaxed);
        self.rms.store(rms, Ordering::Relaxed);
    }

    pub fn read(&self) -> Level {
        Level::from_scaled(
            self.peak.load(Ordering::Relaxed),
            self.rms.load(Ordering::Relaxed),
        )
    }

    /// 停止录音时清零，避免 UI 停在最后一帧的高电平上。
    pub fn reset(&self) {
        self.peak.store(0, Ordering::Relaxed);
        self.rms.store(0, Ordering::Relaxed);
    }
}

/// 波形历史。
///
/// 单写者（音频线程）多读者（UI）的环形观察器：音频线程往 `head` 位置写一个窗口的
/// 峰值，然后 `head += 1`；UI 从 `head` 往回读最近的有效槽位。
///
/// 没有锁，因为音频回调里不能等。代价是 UI 可能读到正在被写的那个槽（拿到上一轮
/// 的值），这在一条滚动的波形上是一个像素的差别，没有任何人有能力看出来。
pub struct Waveform {
    peaks: Vec<AtomicU32>,
    rms: Vec<AtomicU32>,
    /// 下一个要写的槽（单调递增，取模得到真实下标）。
    head: AtomicUsize,
    /// 累计写入了多少个窗口，用来判断缓冲填了多少。
    written: AtomicUsize,
    /// 一个窗口对应多少帧（采样数 ÷ 声道数）。
    frames_per_window: AtomicU32,
    /// 当前窗口里已累计的帧数。
    pending: AtomicU32,
    /// 当前窗口内的最大峰值（千分位）。
    window_peak: AtomicU32,
    /// 当前窗口内的最后一个 RMS（千分位），用作"响度"的近似。
    window_rms: AtomicU32,
}

impl Waveform {
    pub fn new(sample_rate: u32) -> Self {
        let frames = ((sample_rate as u64 * WAVEFORM_WINDOW_MS) / 1000).max(1) as u32;
        Self {
            peaks: (0..WAVEFORM_SLOTS).map(|_| AtomicU32::new(0)).collect(),
            rms: (0..WAVEFORM_SLOTS).map(|_| AtomicU32::new(0)).collect(),
            head: AtomicUsize::new(0),
            written: AtomicUsize::new(0),
            frames_per_window: AtomicU32::new(frames),
            pending: AtomicU32::new(0),
            window_peak: AtomicU32::new(0),
            window_rms: AtomicU32::new(0),
        }
    }

    /// 换设备重开时按新采样率重算窗口长度。
    ///
    /// 构造时按 48kHz 猜一个，但真实设备的采样率要开了才知道（可能是 44100、
    /// 也可能是 16k 的会议麦克风）。用错的采样率算窗口，波形密度会跟着设备变。
    pub fn configure(&self, sample_rate: u32) {
        let frames = ((sample_rate as u64 * WAVEFORM_WINDOW_MS) / 1000).max(1) as u32;
        self.frames_per_window.store(frames, Ordering::Relaxed);
        self.pending.store(0, Ordering::Relaxed);
    }

    /// 音频线程每块调一次。`frames` 是这一块的有效帧数。
    ///
    /// 攒够一个窗口才落一格：这样波形的横向密度由时间决定，而不是由设备的块大小
    /// 决定——不同麦克风的 `frames_per_chunk` 差好几倍，按块计数会让波形密度随
    /// 设备变化。
    pub fn observe(&self, level: Level, frames: u32) {
        let (peak, rms) = level.to_scaled();
        // 窗口内的峰值取最大：一段窗口里最响的那一刻才是这段该有的高度。
        self.window_peak.fetch_max(peak, Ordering::Relaxed);
        self.window_rms.store(rms, Ordering::Relaxed);

        let pending = self.pending.fetch_add(frames, Ordering::Relaxed) + frames;
        let per = self.frames_per_window.load(Ordering::Relaxed).max(1);
        if pending < per {
            return;
        }
        self.pending.store(0, Ordering::Relaxed);

        let head = self.head.fetch_add(1, Ordering::Relaxed);
        let slot = head % WAVEFORM_SLOTS;
        self.peaks[slot].store(self.window_peak.swap(0, Ordering::Relaxed), Ordering::Relaxed);
        self.rms[slot].store(self.window_rms.load(Ordering::Relaxed), Ordering::Relaxed);
        self.written.fetch_add(1, Ordering::Relaxed);
    }

    /// 按时间顺序返回已填充的窗口（最旧在前）。值域 `0..=1000`。
    pub fn snapshot(&self) -> Vec<u32> {
        let written = self.written.load(Ordering::Acquire);
        if written == 0 {
            return Vec::new();
        }
        let filled = written.min(WAVEFORM_SLOTS);
        let head = self.head.load(Ordering::Acquire);
        let start = head + WAVEFORM_SLOTS - filled;
        let mut out = Vec::with_capacity(filled);
        for i in 0..filled {
            out.push(self.peaks[(start + i) % WAVEFORM_SLOTS].load(Ordering::Relaxed));
        }
        out
    }

    /// 与 `snapshot` 同序的 RMS，用来区分"一下爆音"和"持续响"。
    pub fn snapshot_rms(&self) -> Vec<u32> {
        let written = self.written.load(Ordering::Acquire);
        if written == 0 {
            return Vec::new();
        }
        let filled = written.min(WAVEFORM_SLOTS);
        let head = self.head.load(Ordering::Acquire);
        let start = head + WAVEFORM_SLOTS - filled;
        let mut out = Vec::with_capacity(filled);
        for i in 0..filled {
            out.push(self.rms[(start + i) % WAVEFORM_SLOTS].load(Ordering::Relaxed));
        }
        out
    }

    /// 开始新一段录音时清空。上一次的波形不该出现在新录音的左边。
    pub fn reset(&self) {
        self.head.store(0, Ordering::Relaxed);
        self.written.store(0, Ordering::Relaxed);
        self.pending.store(0, Ordering::Relaxed);
        self.window_peak.store(0, Ordering::Relaxed);
        self.window_rms.store(0, Ordering::Relaxed);
        for slot in 0..WAVEFORM_SLOTS {
            self.peaks[slot].store(0, Ordering::Relaxed);
            self.rms[slot].store(0, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn silence_is_zero() {
        let level = Level::from_samples(&[0.0; 480]);
        assert_eq!(level.peak, 0.0);
        assert_eq!(level.rms, 0.0);
    }

    /// 峰值取绝对值最大的那个，RMS 是均方根——两者语义不同，不能混。
    #[test]
    fn peak_and_rms_differ_on_a_spike() {
        // 一个满幅尖峰 + 其余静音：峰值 1.0，RMS 明显小于 1。
        let mut samples = vec![0.0f32; 100];
        samples[0] = 1.0;
        let level = Level::from_samples(&samples);
        assert!((level.peak - 1.0).abs() < 1e-6);
        assert!(level.rms < 0.2, "RMS 应当远小于峰值，实际 {}", level.rms);
    }

    /// 超过 ±1 的样本要裁到 1.0，不能让电平条爆表。
    #[test]
    fn out_of_range_samples_are_clamped() {
        let level = Level::from_samples(&[5.0, -7.0]);
        assert_eq!(level.peak, 1.0);
    }

    /// 跨线程共享的往返：publish 之后 read 拿到同一个值（千分位精度）。
    #[test]
    fn publishing_scales_without_losing_signal() {
        let meter = LevelMeter::new();
        meter.publish(Level { peak: 0.753, rms: 0.412 });
        let back = meter.read();
        assert!((back.peak - 0.753).abs() < 1e-3);
        assert!((back.rms - 0.412).abs() < 1e-3);
    }

    #[test]
    fn resetting_clears_the_meter() {
        let meter = LevelMeter::new();
        meter.publish(Level { peak: 1.0, rms: 0.9 });
        meter.reset();
        assert_eq!(meter.read(), Level::default());
    }
}

    /// 一帧一个窗口：采样率 48000、窗口 30ms 就是 1440 帧。
    #[test]
    fn a_window_closes_after_enough_frames() {
        let wave = Waveform::new(48000);
        // 1439 帧还不够。
        wave.observe(Level { peak: 0.5, rms: 0.3 }, 1439);
        assert!(wave.snapshot().is_empty(), "不满一个窗口不该落格");
        // 再来 1 帧刚好够。
        wave.observe(Level { peak: 0.5, rms: 0.3 }, 1);
        assert_eq!(wave.snapshot().len(), 1);
    }

    /// 窗口高度取**窗口内最响的那一刻**，不是最后一块。否则一个短促的爆音会被
    /// 紧跟其后的安静块盖掉，波形上就看不见了。
    #[test]
    fn a_window_keeps_its_loudest_moment() {
        let wave = Waveform::new(48000);
        wave.observe(Level { peak: 0.9, rms: 0.5 }, 700);
        wave.observe(Level { peak: 0.02, rms: 0.01 }, 740);
        let peaks = wave.snapshot();
        assert_eq!(peaks.len(), 1);
        assert_eq!(peaks[0], 900, "应当保留窗口内 0.9 的峰值");

        // 下一个窗口重新开始记。
        wave.observe(Level { peak: 0.03, rms: 0.02 }, 2000);
        assert_eq!(wave.snapshot()[1], 30, "新窗口不该继承上一个窗口的峰值");
    }

    /// 缓冲容量固定：写 1000 个窗口也只留 256 个。
    /// 这条守的是"录音越长内存越大"那个反面。
    #[test]
    fn the_buffer_never_grows_past_its_capacity() {
        let wave = Waveform::new(48000);
        for _ in 0..1000 {
            wave.observe(Level { peak: 0.4, rms: 0.2 }, 1440);
        }
        assert_eq!(wave.snapshot().len(), WAVEFORM_SLOTS);
    }

    /// 快照按时间顺序，最旧在前、最新在后。前端从左侧画到右侧靠的就是这个顺序。
    #[test]
    fn a_snapshot_runs_oldest_to_newest() {
        let wave = Waveform::new(48000);
        for step in 1..=5u32 {
            wave.observe(Level { peak: step as f32 / 10.0, rms: 0.1 }, 1440);
        }
        let peaks = wave.snapshot();
        assert_eq!(peaks, vec![100, 200, 300, 400, 500]);
    }

    /// 环形绕回去之后顺序仍然正确——这是最容易写错的地方。
    #[test]
    fn ordering_survives_wrapping_past_the_end() {
        let wave = Waveform::new(48000);
        let total = WAVEFORM_SLOTS + 10;
        for step in 0..total {
            // 用递增的幅度编码写入顺序，便于验证顺序。
            let peak = (step % 1000) as f32 / 1000.0;
            wave.observe(Level { peak, rms: 0.0 }, 1440);
        }
        let peaks = wave.snapshot();
        assert_eq!(peaks.len(), WAVEFORM_SLOTS);
        // 最后一个应当是最后一次写入的那个值。
        assert_eq!(peaks[WAVEFORM_SLOTS - 1], ((total - 1) % 1000) as u32);
        // 第一个应当是"最早还在缓冲里的那个"。
        assert_eq!(peaks[0], (total - WAVEFORM_SLOTS) as u32 % 1000);
    }

    #[test]
    fn resetting_empties_the_waveform() {
        let wave = Waveform::new(48000);
        wave.observe(Level { peak: 1.0, rms: 1.0 }, 1440);
        assert_eq!(wave.snapshot().len(), 1);
        wave.reset();
        assert!(wave.snapshot().is_empty());
        assert!(wave.snapshot_rms().is_empty());
    }

    /// RMS 与 peak 分开存：一下爆音和持续响在同一高度下应该有不同 RMS。
    #[test]
    fn rms_is_kept_separately_from_peak() {
        let wave = Waveform::new(48000);
        wave.observe(Level { peak: 0.8, rms: 0.05 }, 1440);
        assert_eq!(wave.snapshot()[0], 800);
        assert_eq!(wave.snapshot_rms()[0], 50);
    }
