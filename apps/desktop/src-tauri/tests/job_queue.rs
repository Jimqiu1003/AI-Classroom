use classroom_storage::{migrate_library_schema, next_queued_job, rank_job};
use rusqlite::Connection;

#[test]
fn boosts_queued_jobs_and_ages_waiting_jobs_without_losing_legacy_queue_entries() {
    let mut db = Connection::open_in_memory().unwrap();
    migrate_library_schema(&mut db, None).unwrap();
    db.execute_batch("INSERT INTO jobs(lesson) VALUES ('old'), ('urgent'), ('legacy')")
        .unwrap();
    rank_job(&db, "old", 0).unwrap();
    rank_job(&db, "urgent", 3).unwrap();
    db.execute_batch(
        "UPDATE job_queue_order SET queued_at = 500 WHERE lesson = 'old';
                      UPDATE job_queue_order SET queued_at = 700 WHERE lesson = 'urgent';",
    )
    .unwrap();
    assert_eq!(next_queued_job(&db, 710).unwrap().as_deref(), Some("old"));
    db.execute("DELETE FROM jobs WHERE lesson='old'", [])
        .unwrap();
    assert_eq!(
        next_queued_job(&db, 710).unwrap().as_deref(),
        Some("urgent")
    );
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM job_queue_order WHERE lesson='old'",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        0
    );
    db.execute("DELETE FROM jobs WHERE lesson='urgent'", [])
        .unwrap();
    assert_eq!(
        next_queued_job(&db, 711).unwrap().as_deref(),
        Some("legacy")
    );
    assert!(rank_job(&db, "legacy", 4).is_err());
    assert!(rank_job(&db, "missing", 2).is_err());
}

#[test]
fn starter_and_full_dispatchers_claim_disjoint_queued_work() {
    let mut db = Connection::open_in_memory().unwrap();
    migrate_library_schema(&mut db, None).unwrap();
    classroom_storage::save(
        &db,
        &serde_json::json!({
            "id":"one", "course":"Math", "workflow_run":{"profile":"starter"}
        }),
    )
    .unwrap();
    classroom_storage::save(
        &db,
        &serde_json::json!({
            "id":"two", "course":"Math", "workflow_run":{"profile":"qwen"}
        }),
    )
    .unwrap();
    db.execute_batch("INSERT INTO jobs(lesson) VALUES ('one'), ('two');")
        .unwrap();
    assert_eq!(
        classroom_storage::next_queued_for_lane(&db, 1, Some(true))
            .unwrap()
            .as_deref(),
        Some("one")
    );
    assert_eq!(
        classroom_storage::next_queued_for_lane(&db, 1, Some(false))
            .unwrap()
            .as_deref(),
        Some("two")
    );
}
