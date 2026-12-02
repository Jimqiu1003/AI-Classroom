//! Tauri 命令层。
//!
//! 命令只做三件事：取 state、调 `RecordingManager`、把错误转成前端能显示的形状。
//! 所有参数都在这里再校验一遍——前端传来的东西一律不信任。
//!
//! # 导入为什么在命令层而不是录音层
//!
//! 录音模块的职责到「一个校验合格的 WAV」为止。把它写进课堂库是存储层的事，
//! 而存储层的入口 `import_files` 需要 `&mut Connection`，也就是 `Store.db`。
//! 让录音模块去拿数据库连接会把两个模块耦死；在命令层做这一步，录音模块可以
//! 完全不知道 SQLite 的存在。

use super::error::RecordingError;
use super::capture::{DeviceInfo, Permission};
use super::{session, StartRequest, StopResult, RecordingStatus};
use crate::Store;
use std::path::PathBuf;

type CommandResult<T> = std::result::Result<T, String>;

fn text(error: RecordingError) -> String {
    error.to_string()
}

#[tauri::command]
pub fn list_recording_devices(
    store: tauri::State<Store>,
) -> CommandResult<Vec<DeviceInfo>> {
    store.recording.list_devices().map_err(text)
}

#[tauri::command]
pub fn recording_permission_status(store: tauri::State<Store>) -> Permission {
    store.recording.permission()
}

#[tauri::command]
pub fn recording_status(store: tauri::State<Store>) -> RecordingStatus {
    store.recording.status()
}

/// 最近一段时间的波形。前端按自己的帧率拉，后端不推。
///
/// 只回振幅，不回 PCM：任务书禁止把原始音频送进 IPC，而且 256 个 u32 的序列化
/// 成本是每帧两三千字节，比一路音频流小四个数量级。
#[tauri::command]
pub fn recording_waveform(store: tauri::State<Store>) -> super::WaveformSnapshot {
    store.recording.waveform()
}

#[tauri::command]
pub fn recording_start(
    store: tauri::State<Store>,
    request: StartRequest,
) -> CommandResult<RecordingStatus> {
    store.recording.start(request).map_err(text)
}

#[tauri::command]
pub fn recording_stop(
    app: tauri::AppHandle,
    store: tauri::State<Store>,
) -> CommandResult<StopResult> {
    let result = store.recording.stop().map_err(text)?;
    // 命令的返回值只到发起调用的那个窗口；事件让别的页面也知道录完了。
    super::monitor::completed(&app, &result);
    Ok(result)
}

/// 启动时扫描到、或由前端主动查询的可恢复录音。
///
/// 返回的是核对过文件的条目：时长从 WAV 头算，不信清单里记的数。
#[tauri::command]
pub fn recording_recoverable(store: tauri::State<Store>) -> Vec<super::recovery::Recoverable> {
    store.recording.scan_recoverable()
}

/// 把一条中断的录音整理成可导入状态：改正式扩展名、按文件修正清单。
///
/// 只是**准备**，不导入。用户看到时长与文件都正常之后，再走 `recording_import`。
#[tauri::command]
pub fn recording_recover(
    store: tauri::State<Store>,
    session_id: String,
) -> CommandResult<RecoverOutcome> {
    let (session_id, duration_seconds) = store.recording.recover(&session_id).map_err(text)?;
    Ok(RecoverOutcome {
        session_id,
        duration_seconds,
    })
}

#[derive(serde::Serialize)]
pub struct RecoverOutcome {
    pub session_id: String,
    pub duration_seconds: f64,
}

/// 丢弃一条没导入的录音。只删暂存目录里的文件，不碰课堂库。
#[tauri::command]
pub fn recording_discard(
    store: tauri::State<Store>,
    session_id: String,
) -> CommandResult<()> {
    store.recording.discard(&session_id).map_err(text)
}

/// 把录好的音频导入课堂库，创建一节新课堂。
///
/// 用 `Sources::Link`：录音文件就在库根的 `recording-staging/` 下，与 `objects/`
/// 同卷，硬链接是零拷贝。跨卷时存储层会自动退回复制，不需要这里判断。
///
/// 导入成功后删掉暂存文件与清单。**失败时不删**——那可能是用户唯一的录音。
#[tauri::command]
pub fn recording_import(
    store: tauri::State<Store>,
    session_id: String,
) -> CommandResult<String> {
    // 会话 id 会成为文件名，先挡住路径穿越。
    if session_id.is_empty()
        || session_id.contains('/')
        || session_id.contains('\\')
        || session_id.contains("..")
    {
        return Err(RecordingError::UnknownSession(session_id).to_string());
    }

    let manifest = session::load_manifest(&store.root, &session_id).map_err(text)?;
    let audio: PathBuf = session::audio_path(&store.root, &manifest);

    if !audio.is_file() {
        return Err(format!(
            "录音文件不存在：{}",
            audio.display()
        ));
    }

    // 导入前再验一次。文件可能被外部改动过，而这一步之后再出错就是课堂记录
    // 指向一个坏文件了。
    let reader = hound::WavReader::open(&audio)
        .map_err(|e| format!("录音文件无法读取：{e}"))?;
    if reader.len() == 0 {
        return Err("录音文件是空的".to_owned());
    }
    drop(reader);

    let mut db = store.db.lock().map_err(|_| "数据库忙".to_owned())?;
    let lesson_id = classroom_storage::import_files(
        &store.root,
        &mut db,
        None,
        manifest.course.clone(),
        manifest.title.clone(),
        manifest.date.clone(),
        classroom_storage::Sources::Link(vec![audio.clone()]),
    )
    .map_err(|e| format!("导入课堂失败：{e}"))?;

    drop(db);

    // 到这里课堂里已经有独立的一份（硬链接或副本）。暂存文件可以删了。
    if let Err(error) = store.recording.finish_import(&session_id) {
        // 导入本身成功了，清理失败不该让用户看到"录音没导入"。
        eprintln!("录音已导入，但清理暂存文件失败：{error}");
    }

    Ok(lesson_id)
}
