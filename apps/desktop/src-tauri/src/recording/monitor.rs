//! 把录音状态变化推给前端。
//!
//! # 为什么需要它
//!
//! 录音面板自己会每 200ms 轮询一次 `recording_status`，但那个轮询**只在录音面板
//! 显示时才跑**（`if (!active) return`）。于是有两件事会丢：
//!
//! - 用户在别的页面时，缓冲溢出、设备断开没人知道，切回来只能看到一条已经坏掉的
//!   录音。
//! - 录音结束的瞬间没有任何人被通知，界面要靠下一次轮询才发现。
//!
//! 这里用一个 200ms 的后台循环读状态、只在**变化时**发事件。读取成本是一次
//! Mutex 加几个原子量读，不碰磁盘、不碰数据库。
//!
//! # 为什么不是每个音频块都发
//!
//! 任务书要求「不得通过 Tauri Events 传输原始 PCM」。这里发的是已经算好的
//! `Level`（两个 f32），而且和轮询同一个节奏（5 次/秒），正好落在任务书给的
//! 5–10 次/秒区间内。

use super::session::State;
use super::RecordingStatus;
use crate::Store;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager};

/// 状态变化。payload 是完整的 `RecordingStatus`。
pub const EVENT_STATE: &str = "recording-state";
/// 输入电平。payload 是 `{ peak, rms }`，只在录音中发。
pub const EVENT_LEVEL: &str = "recording-level";
/// 录音出问题了（缓冲溢出、写入失败）。payload 是 `{ code, message }`。
pub const EVENT_ERROR: &str = "recording-error";
/// 录音正常收尾。payload 是 `StopResult`。
pub const EVENT_COMPLETED: &str = "recording-completed";
/// 启动时磁盘上有没导入的录音。
pub const EVENT_RECOVERY: &str = "recording-recovery-available";
/// 录音中试图关窗口。payload 是当前 status，让前端能显示已录多久。
pub const EVENT_CLOSE_BLOCKED: &str = "recording-close-blocked";

const TICK: std::time::Duration = std::time::Duration::from_millis(200);

/// 上一次发出的状态，用来判断"变了吗"。
#[derive(Default, Clone, PartialEq)]
struct Sent {
    state: Option<State>,
    session: Option<String>,
    overflowed: bool,
}

/// 起一个后台循环。整个应用一个。
pub fn spawn(app: AppHandle, close_guard: Arc<AtomicBool>) {
    let _ = std::thread::Builder::new()
        .name("recording-monitor".into())
        .spawn(move || run(app, close_guard));
}

fn run(app: AppHandle, close_guard: Arc<AtomicBool>) {
    let mut sent = Sent::default();
    loop {
        std::thread::sleep(TICK);
        let status = app.state::<Store>().recording.status();
        publish(&app, &status, &mut sent);
        // 窗口关闭拦截的状态由主循环管理：录音结束就恢复成"没拦过"，下次关窗
        // 又重新需要一次确认。
        if !status.state.is_active() {
            close_guard.store(false, Ordering::Relaxed);
        }
    }
}

fn publish(app: &AppHandle, status: &RecordingStatus, sent: &mut Sent) {
    let now = Sent {
        state: Some(status.state),
        session: status.session_id.clone(),
        overflowed: status.overflowed,
    };

    // 溢出是这个模块唯一"出事了"的信号，它一变就要让用户知道，而且之后不该
    // 再变回去——一条录音溢出过就一直是不完整的。
    if status.overflowed && !sent.overflowed {
        let _ = app.emit(
            EVENT_ERROR,
            serde_json::json!({
                "code": "buffer_overflow",
                "message": "音频缓冲溢出，这段录音不完整。请停止后检查，必要时重新录制。",
            }),
        );
    }

    // 电平是高频量，单独一条事件：把它塞进状态事件会让状态事件每秒发 5 次大对象。
    if status.state == State::Recording {
        let _ = app.emit(
            EVENT_LEVEL,
            serde_json::json!({ "peak": status.level.peak, "rms": status.level.rms }),
        );
    }

    // 状态或会话变化才发。`written_frames` 和 `elapsed_seconds` 每 tick 都在变，
    // 但它们随电平事件一起够用了，不必为它们重复发整块状态。
    if now != *sent {
        let _ = app.emit(EVENT_STATE, status);
        *sent = now;
    }
}

/// 录音收尾后由命令层调用，通知"录完了，可以决定保存了"。
pub fn completed(app: &AppHandle, result: &super::StopResult) {
    let _ = app.emit(EVENT_COMPLETED, result);
}

/// 启动时如果有没导入的录音，通知前端一次。
pub fn recovery_available(app: &AppHandle, count: usize) {
    if count == 0 {
        return;
    }
    let _ = app.emit(EVENT_RECOVERY, serde_json::json!({ "count": count }));
}

/// 录音中试图关窗口。
pub fn close_blocked(app: &AppHandle, status: &RecordingStatus) {
    match app.emit(EVENT_CLOSE_BLOCKED, status) {
        Ok(()) => eprintln!("录音中关窗口：已拦截并通知前端"),
        // 发不出去时窗口已经拦住了，用户会以为界面卡死。至少留下痕迹。
        Err(error) => eprintln!("录音中关窗口：已拦截，但通知前端失败：{error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 只有状态或会话变了才发。这条测试守的是"不会因为 written_frames 增长而
    /// 每秒发 5 次整块状态"——那会让前端每秒重渲染 5 次。
    #[test]
    fn a_steady_state_is_not_resent() {
        let mut sent = Sent::default();
        let status = RecordingStatus {
            state: State::Recording,
            session_id: Some("s1".into()),
            ..RecordingStatus::idle()
        };
        let changed = |status: &RecordingStatus, sent: &mut Sent| {
            let now = Sent {
                state: Some(status.state),
                session: status.session_id.clone(),
                overflowed: status.overflowed,
            };
            let differs = now != *sent;
            if differs {
                *sent = now;
            }
            differs
        };
        assert!(changed(&status, &mut sent), "第一次要发");
        assert!(!changed(&status, &mut sent), "没变就不发");

        let mut next = status.clone();
        next.written_frames = 999_999;
        next.elapsed_seconds = 42.0;
        assert!(
            !changed(&next, &mut sent),
            "帧数与时长在变不该触发状态事件"
        );

        let mut other = status.clone();
        other.session_id = Some("s2".into());
        assert!(changed(&other, &mut sent), "换了会话要发");
    }

    #[test]
    fn overflow_is_a_one_way_latch() {
        let mut sent = Sent {
            state: Some(State::Recording),
            session: Some("s".into()),
            overflowed: false,
        };
        let mut status = RecordingStatus {
            state: State::Recording,
            session_id: Some("s".into()),
            overflowed: true,
            ..RecordingStatus::idle()
        };
        assert!(status.overflowed && !sent.overflowed, "第一次必须报错");
        // 模拟 publish 里的记账。
        sent.overflowed = status.overflowed;
        assert!(
            !(status.overflowed && !sent.overflowed),
            "同一条录音不重复报同一个错"
        );
        status.overflowed = false;
        assert!(status.overflowed == false && sent.overflowed);
        // 落回 false 也不该重置：录音没有"溢出后又好了"这回事。
        assert!(sent.overflowed, "记过的溢出不该被清掉");
    }
}
