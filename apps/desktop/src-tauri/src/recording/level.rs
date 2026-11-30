//! 输入电平。
//!
//! 前端要「实时显示麦克风输入音量」，而音频快照每秒有几十块。这里的做法是：
//! 采集线程每块算一次，写入共享的原子值；UI 每秒读几次，只读原子值。
//!
//! 不通过 Tauri 事件传每个音频块——那会让 IPC 成为录音链路的一部分，任务书明确
//! 禁止。

use std::sync::atomic::{AtomicU32, Ordering};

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
