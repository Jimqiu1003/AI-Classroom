use classroom_storage::Workflow;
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
fn starter_graph_never_requires_gpu_notes_or_cloud_nodes() {
    let lesson = json!({"assets":[{"id":"audio","kind":"audio"}, {"id":"deck","kind":"slides"}]});
    let flow = Workflow::for_lesson(&lesson, "starter").unwrap();
    assert_eq!(flow.nodes.len(), 1);
    assert_eq!(flow.next_ready().unwrap().unwrap().key, "audio/asr");
}
