//! Read-only drill for the real classroom library.
//!
//! Backs a library up, restores the backup into a fresh directory, and reports what
//! came back in both copies. The source library is opened read-only and never written.
//!
//! Usage:
//!   cargo run --example verify_library_backup -- <library> <backup-dir> <restore-dir>
//!
//! Neither target directory may exist yet; the restore reports a failure rather than
//! overwriting anything.

use classroom_storage::{backup_library, restore_library_backup};
use rusqlite::{Connection, OpenFlags};
use std::{error::Error, path::PathBuf, time::Instant};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1).map(PathBuf::from);
    let root = args
        .next()
        .ok_or("usage: verify_library_backup <library> <backup-dir> <restore-dir>")?;
    let backup = args.next().ok_or("missing <backup-dir>")?;
    let restore = args.next().ok_or("missing <restore-dir>")?;

    let started = Instant::now();
    let source = Connection::open_with_flags(
        root.join("database/classroom.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    backup_library(&source, &root, &backup)?;
    println!(
        "backup  {:>8.2}s  {}",
        started.elapsed().as_secs_f64(),
        backup.display()
    );
    drop(source);

    let started = Instant::now();
    restore_library_backup(&backup, &restore)?;
    println!(
        "restore {:>8.2}s  {}",
        started.elapsed().as_secs_f64(),
        restore.display()
    );

    println!("\n{:<10} {:>10} {:>10}", "table", "source", "restored");
    let original = Connection::open_with_flags(
        root.join("database/classroom.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let restored = Connection::open_with_flags(
        restore.join("database/classroom.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut mismatch = false;
    for table in ["lessons", "removed_lessons", "courses", "jobs"] {
        let from = count(&original, table);
        let to = count(&restored, table);
        println!("{:<10} {:>10} {:>10}", table, from, to);
        mismatch |= from != to;
    }

    println!("\n{:<28} {:>8}", "lesson", "notes");
    for (id, title, notes) in lessons(&original)? {
        let restored_notes = lessons(&restored)?
            .into_iter()
            .find(|(other, _, _)| *other == id)
            .map(|(_, _, notes)| notes)
            .unwrap_or(0);
        println!(
            "{:<28} {:>4} -> {:>4}{}",
            shorten(&title),
            notes,
            restored_notes,
            if restored_notes == notes {
                ""
            } else {
                "  MISMATCH"
            }
        );
        mismatch |= restored_notes != notes;
    }
    if mismatch {
        return Err("restored library does not match the source".into());
    }
    println!("\nevery counted value and every note count matched");
    Ok(())
}

fn count(db: &Connection, table: &str) -> i64 {
    db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
        row.get(0)
    })
    .unwrap_or(-1)
}

/// Lesson id, title, and the number of generated notes across its assets.
fn lessons(db: &Connection) -> Result<Vec<(String, String, usize)>, Box<dyn Error>> {
    let mut statement = db.prepare("SELECT id, data FROM lessons ORDER BY rowid")?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut found = Vec::new();
    for row in rows {
        let (id, raw) = row?;
        let lesson: serde_json::Value = serde_json::from_str(&raw)?;
        let notes = lesson["results"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, value)| key.ends_with("/notes") && value.is_array())
            .map(|(_, value)| value.as_array().map_or(0, Vec::len))
            .sum();
        found.push((id, title(&lesson), notes));
    }
    Ok(found)
}

fn title(lesson: &serde_json::Value) -> String {
    let course = lesson["course"].as_str().unwrap_or("?");
    let name = lesson["title"].as_str().unwrap_or("?");
    format!("{course} · {name}")
}

fn shorten(text: &str) -> String {
    let characters: Vec<char> = text.chars().collect();
    if characters.len() <= 26 {
        return text.to_owned();
    }
    characters[..25].iter().collect::<String>() + "…"
}
