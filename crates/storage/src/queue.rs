use super::{err, Result};
use rusqlite::{params, Connection, OptionalExtension};

pub fn rank_job(db: &Connection, id: &str, priority: u8) -> Result<()> {
    if priority > 3 {
        return Err("任务优先级必须在 0 到 3 之间".into());
    }
    let updated = db
        .execute(
            "INSERT INTO job_queue_order(lesson, priority)
             SELECT lesson, ?2 FROM jobs WHERE lesson=?1
             ON CONFLICT(lesson) DO UPDATE SET priority=excluded.priority",
            params![id, priority],
        )
        .map_err(err)?;
    if updated == 0 {
        return Err("该课堂不在处理队列中".into());
    }
    Ok(())
}

pub fn next_queued_job(db: &Connection, now: i64) -> Result<Option<String>> {
    next_queued_for_lane(db, now, None)
}

pub fn next_queued_for_lane(
    db: &Connection,
    now: i64,
    starter: Option<bool>,
) -> Result<Option<String>> {
    db.query_row(
        "SELECT jobs.lesson FROM jobs
         LEFT JOIN job_queue_order AS ordering ON ordering.lesson=jobs.lesson
         LEFT JOIN lessons ON lessons.id=jobs.lesson
         WHERE ?2 IS NULL OR (COALESCE(json_extract(lessons.data, '$.workflow_run.profile'), '') = 'starter') = ?2
         ORDER BY COALESCE(ordering.priority, 1) * 60
             + MAX(0, ?1 - COALESCE(ordering.queued_at, ?1)) DESC,
             jobs.rowid",
        params![now, starter],
        |row| row.get(0),
    )
    .optional()
    .map_err(err)
}
