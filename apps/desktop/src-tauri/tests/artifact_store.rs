use classroom_storage::{mark_notes_dirty, publish_artifact, publish_notes, read_artifact};
use serde_json::json;
use std::{fs, path::PathBuf};
use uuid::Uuid;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("classroom-artifact-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn immutable_artifacts_deduplicate_and_validate_their_content() {
    let root = Scratch::new();
    let data = json!([{"text": "synthetic notes", "source": 0}]);
    let hash = publish_artifact(&root.0, &data).unwrap();
    assert_eq!(hash, publish_artifact(&root.0, &data).unwrap());
    assert_eq!(read_artifact(&root.0, &hash).unwrap(), data);
    assert!(read_artifact(&root.0, "../unknown").is_err());
    let target = root
        .0
        .join("derived/artifacts")
        .join(format!("{hash}.json"));
    fs::write(&target, b"damaged data").unwrap();
    assert!(read_artifact(&root.0, &hash).is_err());
    assert!(publish_artifact(&root.0, &data).is_err());
    assert_eq!(fs::read(target).unwrap(), b"damaged data");
}

#[test]
fn reruns_keep_previous_notes_and_evidence_until_new_publication_succeeds() {
    let root = Scratch::new();
    let mut lesson = json!({
        "assets": [{"id": "audio"}],
        "results": {"audio/notes": [{"text": "old evidence", "source": 2}]},
        "edits": {"audio/row/2": "manual correction"}
    });
    publish_notes(
        &root.0,
        &mut lesson,
        json!([{"text": "old summary","sources":["audio/0"]}]),
        "2026-11-26".into(),
    )
    .unwrap();
    let previous_hash = lesson["summary_artifact"].as_str().unwrap().to_owned();
    mark_notes_dirty(&mut lesson);
    lesson["results"]["audio/notes"] = json!([{"text": "new evidence", "source": 3}]);
    assert_eq!(lesson["summary"][0]["text"], "old summary");
    assert_eq!(
        lesson["summary_sources"]["audio"][0]["text"],
        "old evidence"
    );

    fs::write(root.0.join("blocked"), b"not a directory").unwrap();
    let before = lesson.clone();
    assert!(publish_notes(
        &root.0.join("blocked"),
        &mut lesson,
        json!([]),
        "later".into()
    )
    .is_err());
    assert_eq!(lesson, before);

    publish_notes(
        &root.0,
        &mut lesson,
        json!([{"text": "new summary","sources":["audio/0"]}]),
        "2026-11-27".into(),
    )
    .unwrap();
    assert_eq!(lesson["summary_dirty"], false);
    assert_eq!(
        lesson["summary_sources"]["audio"][0]["text"],
        "new evidence"
    );
    assert_eq!(lesson["note_versions"][0]["artifact"], previous_hash);
    assert_eq!(
        lesson["note_versions"][0]["sources"]["audio"][0]["text"],
        "old evidence"
    );
    assert_eq!(lesson["edits"]["audio/row/2"], "manual correction");
    assert_eq!(
        read_artifact(&root.0, &previous_hash).unwrap()["summary"][0]["text"],
        "old summary"
    );
}
