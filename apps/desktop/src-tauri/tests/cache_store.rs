use classroom_storage::{
    prune_stage_cache, publish_artifact, read_stage_cache, stage_cache_key, write_stage_cache,
};
use serde_json::json;
use std::{collections::HashSet, fs, path::PathBuf};
use uuid::Uuid;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("classroom-cache-test-{}", Uuid::new_v4()));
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
fn versioned_keys_invalidate_with_changed_inputs_models_prompts_or_options() {
    let original = stage_cache_key(
        "notes",
        1,
        &["input"],
        "model-a",
        "prompt-a",
        &json!({"a": 1}),
    )
    .unwrap();
    let variants = [
        stage_cache_key(
            "notes",
            2,
            &["input"],
            "model-a",
            "prompt-a",
            &json!({"a": 1}),
        ),
        stage_cache_key(
            "notes",
            1,
            &["new"],
            "model-a",
            "prompt-a",
            &json!({"a": 1}),
        ),
        stage_cache_key(
            "notes",
            1,
            &["input"],
            "model-b",
            "prompt-a",
            &json!({"a": 1}),
        ),
        stage_cache_key(
            "notes",
            1,
            &["input"],
            "model-a",
            "prompt-b",
            &json!({"a": 1}),
        ),
        stage_cache_key(
            "notes",
            1,
            &["input"],
            "model-a",
            "prompt-a",
            &json!({"a": 2}),
        ),
    ];
    for variant in variants {
        assert_ne!(variant.unwrap(), original);
    }
}

#[test]
fn cleanup_preserves_leased_entries_other_files_and_authoritative_artifacts() {
    let root = Scratch::new();
    let live = stage_cache_key("notes", 1, &["live"], "model", "prompt", &json!({})).unwrap();
    let unused = stage_cache_key("notes", 1, &["idle"], "model", "prompt", &json!({})).unwrap();
    let tampered = stage_cache_key("notes", 1, &["bad"], "model", "prompt", &json!({})).unwrap();
    let payload = json!([{"text": "synthetic notes"}]);
    assert_eq!(read_stage_cache(&root.0, &live).unwrap(), None);
    write_stage_cache(&root.0, &live, &payload).unwrap();
    write_stage_cache(&root.0, &unused, &payload).unwrap();
    write_stage_cache(&root.0, &tampered, &payload).unwrap();
    let formal_hash = publish_artifact(&root.0, &payload).unwrap();
    let foreign = root.0.join("cache/stage-cache-v1/manual.json");
    fs::write(&foreign, b"manual file").unwrap();
    let invalid = root
        .0
        .join("cache/stage-cache-v1")
        .join(format!("{tampered}.json"));
    fs::write(&invalid, b"damaged data").unwrap();

    assert_eq!(
        prune_stage_cache(&root.0, &HashSet::from([live.clone()])).unwrap(),
        1
    );
    assert_eq!(read_stage_cache(&root.0, &live).unwrap(), Some(payload));
    assert_eq!(read_stage_cache(&root.0, &unused).unwrap(), None);
    assert!(read_stage_cache(&root.0, &tampered).is_err());
    assert!(invalid.is_file() && foreign.is_file());
    assert!(root
        .0
        .join("derived/artifacts")
        .join(format!("{formal_hash}.json"))
        .is_file());
}
