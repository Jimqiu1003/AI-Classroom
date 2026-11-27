use classroom_storage::{
    load, migrate_library_schema, save, save_manual_notes, save_manual_segment,
};
use rusqlite::Connection;
use serde_json::json;

#[test]
fn core_manual_editing_runs_without_models_and_preserves_generated_data() {
    let mut db = Connection::open_in_memory().unwrap();
    migrate_library_schema(&mut db, None).unwrap();
    let synthetic = json!({
        "id":"lesson",
        "assets":[{"id":"audio","kind":"audio"},{"id":"pdf","kind":"slides"}],
        "results":{"audio/asr":[{"text":"generated"}]},
        "edits":{"audio/row/0":"existing correction"},
        "summary":[{"text":"existing summary"}],
    });
    save(&db, &synthetic).unwrap();
    save_manual_notes(&db, "lesson", "手动笔记").unwrap();
    save_manual_segment(&db, "lesson", "audio", None, 12.5, "第一条转录").unwrap();
    let current = load(&db, "lesson").unwrap();
    let segment = current["manual_transcripts"]["audio"][0]["id"]
        .as_str()
        .unwrap();
    save_manual_segment(&db, "lesson", "audio", Some(segment), 13.0, "更新转录").unwrap();

    let current = load(&db, "lesson").unwrap();
    assert_eq!(current["manual_notes"], "手动笔记");
    assert_eq!(current["manual_transcripts"]["audio"][0]["start"], 13.0);
    assert_eq!(
        current["manual_transcripts"]["audio"][0]["text"],
        "更新转录"
    );
    assert_eq!(
        current["manual_transcripts"]["audio"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(current["results"], synthetic["results"]);
    assert_eq!(current["summary"], synthetic["summary"]);
    assert_eq!(current["edits"], synthetic["edits"]);
    assert!(save_manual_segment(&db, "lesson", "pdf", None, 0.0, "wrong source").is_err());
    assert!(save_manual_segment(&db, "lesson", "audio", None, f64::NAN, "invalid").is_err());
    assert_eq!(load(&db, "lesson").unwrap(), current);
}
