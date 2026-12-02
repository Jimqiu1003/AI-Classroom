//! Phase 3 整合验证：录音文件变成正式课堂。
//!
//! 这几条**不需要麦克风**——用合成的 WAV 代替真实录音，所以它们能在 CI 上跑，
//! 也不会占用设备。要验证的是整合点本身：
//!
//! 1. `import_files(Sources::Link)` 能把暂存目录里的录音变成一节课堂
//! 2. 硬链接生效（同卷零拷贝），且删掉暂存文件后课堂里的那份还在
//! 3. 导入失败时暂存文件**不能**被删——那可能是唯一的录音
//!
//! 这些是任务书第 9 节的全部内容。真机采集由 `device_tests` 覆盖，两者互补：
//! 一个证明"能录出来"，一个证明"录出来的能进库"。

use super::error::RecordingError;
use super::session;
use super::{RecordingManager, StartRequest};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

/// 造一个可读的 WAV。不需要麦克风。
fn synthetic_wav(path: &Path, seconds: u32, sample_rate: u32, channels: u16) {
    let spec = hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).expect("建 WAV");
    let frames = sample_rate as u64 * seconds as u64;
    for i in 0..frames {
        // 一个 440 Hz 的方波，非零便于验证内容真的进了库。
        let value = if (i / 55) % 2 == 0 { 8000i16 } else { -8000i16 };
        for _ in 0..channels {
            writer.write_sample(value).expect("写样本");
        }
    }
    writer.finalize().expect("finalize");
}

/// 建一个已迁移的临时库，返回 (库根, 连接)。
fn fixture_root() -> (PathBuf, Connection) {
    let root = std::env::temp_dir().join(format!("rec-import-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("staging")).unwrap();
    let mut db = Connection::open(root.join("classroom.db")).unwrap();
    classroom_storage::configure(&db).unwrap();
    classroom_storage::migrate_library_schema(&mut db, None).unwrap();
    (root, db)
}

/// 把一段"录音"放进暂存目录并写好清单，模拟 `stop()` 之后的状态。
fn seed_recording(root: &Path, title: &str, seconds: u32) -> session::Manifest {
    let session_id = uuid::Uuid::new_v4().to_string();
    let mut manifest = session::Manifest::new(
        session_id.clone(),
        "AP Calculus".into(),
        title.into(),
        "2026-11-30".into(),
        "合成麦克风".into(),
        None,
        48000,
        2,
    );
    manifest.status = session::State::Validating;
    manifest.captured_frames = 48000 * seconds as u64;
    // 模拟 `stop()` 校验通过之后的状态：文件已经改成正式扩展名。
    // `.wav.partial` 不是音频，`kind()` 认不出来，导入会拒绝——这正是
    // 任务书第 9 节第 5 步要求改名的原因，测试里不能绕过它。
    manifest.audio_file = format!("{session_id}.wav");

    std::fs::create_dir_all(session::staging_dir(root)).unwrap();
    let audio = session::audio_path(root, &manifest);
    synthetic_wav(&audio, seconds, 48000, 2);
    session::save_manifest(root, &manifest).unwrap();
    manifest
}

/// 导入主链路：录音 → 课堂 + 资产，且课堂能读回来。
#[test]
fn an_imported_recording_becomes_a_lesson_with_an_asset() {
    let (root, mut db) = fixture_root();
    let manifest = seed_recording(&root, "Unit 3 Lecture", 2);
    let audio = session::audio_path(&root, &manifest);
    let original_bytes = std::fs::metadata(&audio).unwrap().len();

    let lesson_id = classroom_storage::import_files(
        &root,
        &mut db,
        None,
        manifest.course.clone(),
        manifest.title.clone(),
        manifest.date.clone(),
        classroom_storage::Sources::Link(vec![audio.clone()]),
    )
    .expect("导入");

    // 课堂真的在库里，标题与课程对得上。
    let lesson = classroom_storage::load(&db, &lesson_id).expect("读回课堂");
    assert_eq!(lesson["title"], "Unit 3 Lecture");
    assert_eq!(lesson["course"], "AP Calculus");

    // 资产指向库内的副本，而不是暂存目录。
    let assets = lesson["assets"].as_array().expect("有素材");
    assert_eq!(assets.len(), 1);
    let stored = PathBuf::from(assets[0]["path"].as_str().expect("路径"));
    assert!(stored.is_file(), "库内素材应当存在：{}", stored.display());
    assert!(
        !stored.starts_with(session::staging_dir(&root)),
        "素材不能还指在暂存目录里"
    );
    assert_eq!(
        std::fs::metadata(&stored).unwrap().len(),
        original_bytes,
        "库内副本大小应当与原文件一致"
    );

    // 硬链接：删掉暂存文件，库内那份仍然可读。
    // 这是 `Sources::Link` 的核心承诺，也是"导入后可以清理暂存"的前提。
    std::fs::remove_file(&audio).unwrap();
    assert!(
        stored.is_file(),
        "删掉暂存文件后库内副本必须仍在（硬链接语义）"
    );
    let reader = hound::WavReader::open(&stored).expect("库内文件可读");
    assert_eq!(reader.spec().channels, 2);
    assert!(reader.len() > 0);

    std::fs::remove_dir_all(&root).ok();
}

/// 导入之后清掉清单：`finish_import` 做这件事，且不能碰课堂。
#[test]
fn finishing_an_import_removes_the_staging_files_but_keeps_the_lesson() {
    let (root, mut db) = fixture_root();
    let manifest = seed_recording(&root, "Cleanup", 1);
    let audio = session::audio_path(&root, &manifest);

    let lesson_id = classroom_storage::import_files(
        &root,
        &mut db,
        None,
        manifest.course.clone(),
        manifest.title.clone(),
        manifest.date.clone(),
        classroom_storage::Sources::Link(vec![audio.clone()]),
    )
    .expect("导入");

    let manager = RecordingManager::new(root.clone());
    manager.finish_import(&manifest.session_id).expect("清理");

    assert!(!audio.exists(), "暂存音频应当被清掉");
    assert!(
        !session::manifest_path(&root, &manifest.session_id).exists(),
        "清单应当被清掉"
    );
    // 课堂仍在。
    let lesson = classroom_storage::load(&db, &lesson_id).expect("课堂还在");
    let stored = PathBuf::from(lesson["assets"][0]["path"].as_str().unwrap());
    assert!(stored.is_file(), "清理暂存不能影响库内素材");

    std::fs::remove_dir_all(&root).ok();
}

/// 会话 id 会被拼进文件路径，必须挡住穿越。
#[test]
fn a_session_id_that_escapes_the_staging_directory_is_refused() {
    let (root, _db) = fixture_root();
    let manager = RecordingManager::new(root.clone());

    for bad in ["../secret", "..", "a/b", "a\\b", ""] {
        let outcome = manager.discard(bad);
        assert!(
            outcome.is_err(),
            "会话 id {bad:?} 不该被接受——它会删到暂存目录之外"
        );
    }
    std::fs::remove_dir_all(&root).ok();
}

/// 开始请求的字段校验。这些值会直接进 SQLite 的课堂记录，格式不齐后续排序会乱。
#[test]
fn a_start_request_is_validated_before_anything_opens() {
    let (root, _db) = fixture_root();
    let manager = RecordingManager::new(root.clone());

    let cases = [
        (StartRequest { course: "".into(), title: "x".into(), date: "2026-11-30".into(), device: None }, "课程"),
        (StartRequest { course: "AP".into(), title: "  ".into(), date: "2026-11-30".into(), device: None }, "标题"),
        (StartRequest { course: "AP".into(), title: "x".into(), date: "2026-11-30T00:00".into(), device: None }, "日期"),
        (StartRequest { course: "AP".into(), title: "x".into(), date: "26-11-30".into(), device: None }, "日期"),
    ];
    for (request, expected) in cases {
        let error = manager.start(request).expect_err("应当被拒绝");
        let text = error.to_string();
        assert!(
            text.contains(expected),
            "错误信息应当提到 {expected:?}，实际 {text:?}"
        );
    }
    std::fs::remove_dir_all(&root).ok();
}

/// 没有录音时停止要报错，而不是返回一个空结果。
#[test]
fn stopping_without_recording_is_an_error() {
    let (root, _db) = fixture_root();
    let manager = RecordingManager::new(root.clone());
    let error = manager.stop().expect_err("应当报错");
    assert_eq!(error, RecordingError::NotRecording);
    std::fs::remove_dir_all(&root).ok();
}

/// 暂存目录里放着一段没有清单的孤儿音频时，扫描不该报它、更不该删它。
#[test]
fn an_orphan_audio_file_is_left_alone() {
    let (root, _db) = fixture_root();
    std::fs::create_dir_all(session::staging_dir(&root)).unwrap();
    let orphan = session::staging_dir(&root).join("no-manifest.wav.partial");
    std::fs::write(&orphan, b"not a real wav").unwrap();

    let manager = RecordingManager::new(root.clone());
    let found = manager.scan_recoverable();
    assert!(found.is_empty(), "没有清单的文件不能算可恢复");

    // 扫描是只读的——不能顺手删掉别人可能还要排查的东西。
    assert!(orphan.exists(), "扫描不得删除任何文件");

    std::fs::remove_dir_all(&root).ok();
}

/// 导入失败时，源文件和清单**一个都不能少**（任务书 §7.4）。
///
/// 这是这份代码里最贵的一条不变量：录音是用户再也录不出来的东西，而课堂可以
/// 重建。所以失败路径必须保留原件，让用户能重试。
///
/// 用一个只读连接让存储层在写 `lessons` 时失败——这是真实会发生的失败（磁盘只读、
/// 库被别的进程锁住、权限问题），不是构造出来的假错误。
#[test]
fn a_failed_import_keeps_the_recording_on_disk() {
    let (root, db) = fixture_root();
    let manifest = seed_recording(&root, "Keep me", 1);
    let audio = session::audio_path(&root, &manifest);
    let before = std::fs::metadata(&audio).expect("音频存在").len();
    drop(db);

    // 只读打开：任何写入都会失败。
    let mut read_only = Connection::open_with_flags(
        root.join("classroom.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .expect("只读打开");
    let failure = classroom_storage::import_files(
        &root,
        &mut read_only,
        None,
        manifest.course.clone(),
        manifest.title.clone(),
        manifest.date.clone(),
        classroom_storage::Sources::Link(vec![audio.clone()]),
    );
    assert!(failure.is_err(), "只读库上导入应当失败");

    // 关键断言：失败之后原始音频与清单都还在，大小一点没变。
    assert!(audio.is_file(), "导入失败后原始录音必须保留");
    assert_eq!(
        std::fs::metadata(&audio).unwrap().len(),
        before,
        "原始录音不该被改动"
    );
    assert!(
        session::manifest_path(&root, &manifest.session_id).is_file(),
        "清单也必须保留，否则这条录音再也找不回来"
    );

    // 而且它还能被重新读出来——保留一个读不出的文件等于没保留。
    let reader = hound::WavReader::open(&audio).expect("原始录音仍然可读");
    assert!(reader.len() > 0);

    std::fs::remove_dir_all(&root).ok();
}
