use classroom_storage::{
    fingerprint_reuses, read_fingerprint, write_fingerprint, CloudPlan, FingerprintInputs, FingerprintPrompt,
    StageFingerprint, Workflow,
};
use serde_json::json;

#[test]
fn persisted_full_workflow_resumes_from_completed_dependencies() {
    let lesson = json!({"assets":[
        {"id":"audio","kind":"audio","sha256":"immutable-input"},
        {"id":"slides","kind":"slides","sha256":"presentation"}
    ]});
    let mut flow = Workflow::for_lesson(&lesson, "qwen").unwrap();
    assert!(flow.start("audio/notes").is_err());
    flow.start("audio/asr").unwrap();
    flow.finish("audio/asr", Some("durable-artifact".into()))
        .unwrap();
    flow.start("audio/speakers").unwrap();

    let snapshot = serde_json::to_string(&flow).unwrap();
    let mut resumed: Workflow = serde_json::from_str(&snapshot).unwrap();
    assert!(resumed.next_ready().is_err());
    resumed.recover(false).unwrap();
    let mut executed = Vec::new();
    while let Some(next) = resumed.next_ready().unwrap().cloned() {
        resumed.start(&next.key).unwrap();
        resumed.finish(&next.key, None).unwrap();
        executed.push(next.key);
    }
    assert_eq!(
        executed,
        [
            "audio/speakers",
            "audio/verify",
            "audio/cleanup",
            "audio/notes",
            "slides/vision",
            "slides/notes",
            "summary"
        ]
    );
    assert_eq!(
        resumed.completed["audio/asr"].as_deref(),
        Some("durable-artifact")
    );
}

#[test]
fn cloud_resume_requires_manual_approval_after_an_uncertain_request() {
    let lesson = json!({"assets":[{"id":"deck","kind":"slides","sha256":"before"}]});
    let mut flow = Workflow::for_lesson(&lesson, "qwen").unwrap();
    flow.start("deck/vision").unwrap();
    assert!(flow.recover(true).unwrap_err().contains("重新授权"));
    assert_eq!(flow.active.as_deref(), Some("deck/vision"));
    assert!(flow
        .check_input(&json!({"assets":[{"id":"deck","kind":"slides","sha256":"after"}]}))
        .is_err());
}

#[test]
fn a_cloud_approval_survives_reload_and_rejects_changed_inputs() {
    let lesson = json!({
        "id": "lesson",
        "title": "Chapter 2",
        "course": "English",
        "assets": [{
            "id": "deck", "name": "Lesson.pdf", "kind": "pdf", "sha256": "a".repeat(64)
        }],
        "edits": {"deck/note/0": "Reviewed"}
    });
    let route = json!({"provider": "OpenAI", "model": "example", "reuse_console": false});
    let plan = CloudPlan::for_lesson(&lesson, "qwen", &route).unwrap();
    let mut workflow = Workflow::for_lesson(&lesson, "qwen").unwrap();
    let legacy: Workflow = serde_json::from_value(serde_json::to_value(&workflow).unwrap()).unwrap();
    assert!(legacy.cloud_plan.is_none());

    workflow.cloud_plan = Some(plan.clone());
    let stored = serde_json::to_value(&workflow).unwrap();
    assert!(!stored.to_string().contains("Reviewed"));
    let resumed: Workflow = serde_json::from_value(stored).unwrap();
    let approval = resumed.cloud_plan.unwrap();
    assert_eq!(approval, plan);
    assert_eq!(approval.route(), &route);
    approval.check(&lesson, "qwen").unwrap();

    let mut changed = lesson.clone();
    changed["edits"]["deck/note/0"] = json!("Different revision");
    assert!(approval.check(&changed, "qwen").is_err());
    changed = lesson.clone();
    changed["assets"][0]["sha256"] = json!("b".repeat(64));
    assert!(approval.check(&changed, "qwen").is_err());
    changed["assets"][0]["sha256"] = json!(null);
    assert!(CloudPlan::for_lesson(&changed, "qwen", &route).is_err());
    assert!(approval.check(&lesson, "whisper").is_err());

    let other_route = json!({"provider": "DeepSeek", "model": "example"});
    let other_plan = CloudPlan::for_lesson(&lesson, "qwen", &other_route).unwrap();
    assert_ne!(approval.approval(), other_plan.approval());
}

#[test]
fn cloud_graph_uses_provider_word_and_speaker_timings_without_local_stages() {
    let lesson = json!({"assets":[{"id":"audio","kind":"audio"}]});
    let mut cloud = Workflow::for_lesson(&lesson, "cloud").unwrap();
    let steps: Vec<_> = cloud.nodes.iter().map(|node| node.operation.as_str()).collect();
    assert_eq!(steps, ["asr", "cleanup", "notes", "summary"]);
    cloud.start("audio/asr").unwrap();
    assert!(cloud.recover(true).is_err());
    let hybrid = Workflow::for_lesson(&lesson, "qwen").unwrap();
    assert!(hybrid.nodes.iter().any(|node| node.operation == "speakers"));
    assert!(hybrid.nodes.iter().any(|node| node.operation == "verify"));
}

#[test]
fn starter_graph_never_requires_gpu_notes_or_cloud_nodes() {
    let lesson = json!({"assets":[{"id":"audio","kind":"audio"}, {"id":"deck","kind":"slides"}]});
    let flow = Workflow::for_lesson(&lesson, "starter").unwrap();
    assert_eq!(flow.nodes.len(), 1);
    assert_eq!(flow.next_ready().unwrap().unwrap().key, "audio/asr");
}

fn fingerprint(digest: &str) -> StageFingerprint {
    StageFingerprint {
        stage: "notes".into(),
        schema_version: Some(2),
        inputs: Some(FingerprintInputs {
            artifacts: vec!["upstream-artifact".into()],
            sources: vec!["source-hash".into()],
        }),
        model: None,
        prompt: Some(FingerprintPrompt {
            bundle_version: Some(2),
            digest: Some(digest.into()),
        }),
        worker: None,
        options: None,
    }
}

#[test]
fn a_lesson_without_a_usable_fingerprint_reads_as_legacy() {
    let mut lesson = json!({"results": {}});
    assert!(read_fingerprint(&lesson, "audio/notes").is_none());
    lesson["stage_fingerprints"] = json!({"audio/notes": null});
    assert!(read_fingerprint(&lesson, "audio/notes").is_none());
    lesson["stage_fingerprints"] = json!({"audio/notes": "not a fingerprint"});
    assert!(
        read_fingerprint(&lesson, "audio/notes").is_none(),
        "a payload this build cannot read must fall back to legacy, not to a rerun"
    );
}

#[test]
fn a_fingerprint_round_trips_without_inventing_absent_parts() {
    let mut lesson = json!({});
    write_fingerprint(&mut lesson, "audio/notes", &fingerprint("prompt-a")).unwrap();
    let stored = &lesson["stage_fingerprints"]["audio/notes"];
    assert!(stored["model"].is_null(), "absent parts must be omitted");
    assert!(stored["options"].is_null());
    assert_eq!(stored["prompt"]["digest"], "prompt-a");
    assert_eq!(
        read_fingerprint(&lesson, "audio/notes"),
        Some(fingerprint("prompt-a"))
    );
}

#[test]
fn fingerprints_revalidate_only_when_both_sides_have_one() {
    let current = fingerprint("prompt-b");
    assert!(
        fingerprint_reuses(None, &current),
        "a stage finished before fingerprints still reuses its result"
    );
    assert!(fingerprint_reuses(Some(&current), &current));
    assert!(
        !fingerprint_reuses(Some(&fingerprint("prompt-a")), &current),
        "a different prompt must rerun the stage"
    );
}
