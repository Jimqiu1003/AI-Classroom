use super::{err, kind, load, save, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub enum Sources {
    Copy(Vec<PathBuf>),
    Reference(Vec<PathBuf>),
}

pub fn import_files(
    root: &Path,
    db: &mut Connection,
    id: Option<String>,
    course: String,
    title: String,
    date: String,
    sources: Sources,
) -> Result<String> {
    let (paths, reference) = match sources {
        Sources::Copy(paths) => (paths, false),
        Sources::Reference(paths) => (paths, true),
    };
    let mut lesson = match id {
        Some(id) => {
            if db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM jobs WHERE lesson=?1)",
                    [&id],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(err)?
            {
                return Err("课堂正在处理或排队，稍后再补充资料".into());
            }
            load(db, &id)?
        }
        None => json!({
            "id": Uuid::new_v4().to_string(), "course": course, "title": title,
            "date": date, "assets": [], "results": {}, "edits": {}, "history": [],
        }),
    };
    let sid = lesson["id"].as_str().ok_or("课堂缺少 ID")?.to_owned();
    Uuid::parse_str(&sid).map_err(err)?;
    let assets = lesson["assets"].as_array().ok_or("资料记录无效")?;
    if assets.is_empty() && !paths.iter().any(|path| kind(path) == Some("audio")) {
        return Err("新课堂需要至少一份音频".into());
    }

    let batch = Uuid::new_v4().to_string();
    let result = (|| {
        for source in paths {
            let name = source.file_name().ok_or("无文件名")?.to_string_lossy();
            let category = kind(&source).ok_or("不支持的格式")?;
            let extension = source
                .extension()
                .and_then(|value| value.to_str())
                .ok_or("不支持的格式")?
                .to_ascii_lowercase();
            let aid = Uuid::new_v4().to_string();
            if reference {
                let path = source.canonicalize().map_err(err)?;
                if path.starts_with(root.canonicalize().map_err(err)?) {
                    return Err("请选择课堂库之外的外部原件".into());
                }
                let (size, hash) = fingerprint(&path)?;
                append_asset(
                    &mut lesson,
                    json!({
                        "id": aid, "name": name, "kind": category, "path": path,
                        "size": size, "sha256": hash, "storage": "external",
                    }),
                )?;
                continue;
            }
            let directory = owned_dir(root, category, &sid, true)?;
            let dest = directory.join(format!("{aid}.{extension}"));
            let partial = directory.join(format!("{aid}.{extension}.partial"));
            db.execute(
                "INSERT INTO source_imports(batch, lesson, asset, extension) VALUES (?1,?2,?3,?4)",
                params![batch, sid, aid, extension],
            )
            .map_err(err)?;

            let mut input = File::open(source.as_path()).map_err(err)?;
            if !input.metadata().map_err(err)?.is_file() {
                return Err("课堂资料必须是普通文件".into());
            }
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&partial)
                .map_err(err)?;
            let size = io::copy(&mut input, &mut output).map_err(err)?;
            if size == 0 {
                return Err("文件为空".into());
            }
            output.sync_all().map_err(err)?;
            drop(output);

            let (_, hash) = fingerprint(&partial)?;
            append_asset(
                &mut lesson,
                json!({
                    "id": aid, "name": name, "kind": category, "path": dest,
                    "size": size, "sha256": hash, "storage": "owned",
                }),
            )?;
            fs::hard_link(&partial, &dest).map_err(err)?;
            fs::remove_file(partial).map_err(err)?;
        }
        super::mark_notes_dirty(&mut lesson);
        lesson["status"] = json!("待处理");
        let tx = db.transaction().map_err(err)?;
        save(&tx, &lesson)?;
        tx.execute("DELETE FROM source_imports WHERE batch=?1", [&batch])
            .map_err(err)?;
        tx.commit().map_err(err)?;
        Ok(sid)
    })();
    if result.is_err() {
        let _ = recover_imports(root, db, Some(&batch));
    }
    result
}

fn append_asset(lesson: &mut Value, asset: Value) -> Result<()> {
    let assets = lesson["assets"].as_array_mut().ok_or("资料记录无效")?;
    if assets
        .iter()
        .any(|existing| existing["sha256"] == asset["sha256"])
    {
        return Err(format!(
            "疑似重复文件：{}",
            asset["name"].as_str().unwrap_or("资料")
        ));
    }
    assets.push(asset);
    Ok(())
}

fn fingerprint(path: &Path) -> Result<(u64, String)> {
    let mut file = File::open(path).map_err(err)?;
    if !file.metadata().map_err(err)?.is_file() {
        return Err("课堂资料必须是普通文件".into());
    }
    let mut hash = Sha256::new();
    let bytes = io::copy(&mut file, &mut hash).map_err(err)?;
    if bytes == 0 {
        return Err("文件为空".into());
    }
    Ok((bytes, format!("{:x}", hash.finalize())))
}

pub fn verify_external_source(asset: &Value) -> Result<Option<PathBuf>> {
    if asset["storage"] != "external" {
        return Ok(None);
    }
    let path = PathBuf::from(asset["path"].as_str().ok_or("外部资料缺少路径")?);
    let name = asset["name"].as_str().unwrap_or("外部资料");
    let (size, hash) = fingerprint(&path).map_err(|e| format!("{name} 无法读取：{e}"))?;
    if asset["size"].as_u64() != Some(size) || asset["sha256"].as_str() != Some(hash.as_str()) {
        return Err(format!("{name} 已发生变化，请重新导入当前版本"));
    }
    Ok(Some(path))
}

pub fn recover_source_imports(root: &Path, db: &Connection) -> Result<()> {
    recover_imports(root, db, None)
}

fn recover_imports(root: &Path, db: &Connection, batch: Option<&str>) -> Result<()> {
    let mut stmt = db
        .prepare("SELECT lesson, asset, extension FROM source_imports WHERE ?1 IS NULL OR batch=?1")
        .map_err(err)?;
    let intents = stmt
        .query_map([batch], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    drop(stmt);

    for (lesson, asset, extension) in intents {
        Uuid::parse_str(&lesson).map_err(err)?;
        Uuid::parse_str(&asset).map_err(err)?;
        if !extension.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return Err("导入恢复记录包含无效扩展名".into());
        }
        let file = format!("{asset}.{extension}");
        let category = kind(Path::new(&file)).ok_or("导入恢复记录包含未知格式")?;
        let directory = owned_dir(root, category, &lesson, false)?;
        let final_path = directory.join(&file);
        let partial = directory.join(format!("{file}.partial"));
        // A committed lesson and removal of its intents share one transaction.
        // Incomplete bytes and unclaimed publications are retained for recovery.
        quarantine(root, &partial)?;
        let claimed: bool = db
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM (
                        SELECT data FROM lessons WHERE id=?1
                        UNION ALL SELECT data FROM removed_lessons WHERE id=?1
                    ) AS records, json_each(records.data, '$.assets') AS a
                    WHERE json_extract(a.value, '$.id')=?2
                )",
                params![lesson, asset],
                |row| row.get(0),
            )
            .map_err(err)?;
        if !claimed {
            quarantine(root, &final_path)?;
        }
        db.execute("DELETE FROM source_imports WHERE asset=?1", [&asset])
            .map_err(err)?;
    }
    Ok(())
}

fn quarantine(root: &Path, path: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(err(error)),
    };
    if super::library_backup::is_link(&metadata) || !metadata.is_file() {
        return Err("导入恢复遇到非普通文件".into());
    }
    let recovery = checked_dir(root, ".source-recovery", true)?;
    let destination = recovery.join(format!(
        "{}-{}",
        Uuid::new_v4(),
        path.file_name().ok_or("无文件名")?.to_string_lossy()
    ));
    fs::rename(path, destination).map_err(err)
}

fn owned_dir(root: &Path, category: &str, lesson: &str, create: bool) -> Result<PathBuf> {
    let assets = checked_dir(root, "assets", create)?;
    let category = checked_dir(&assets, category, create)?;
    checked_dir(&category, lesson, create)
}

pub(crate) fn checked_dir(parent: &Path, name: &str, create: bool) -> Result<PathBuf> {
    let path = parent.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_dir() && !super::library_backup::is_link(&meta) => Ok(path),
        Ok(_) => Err(format!("课堂资料目录不是普通目录：{}", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if create {
                fs::create_dir(&path).map_err(err)?;
            }
            Ok(path)
        }
        Err(error) => Err(err(error)),
    }
}

/// Remove a lesson from the active catalog while keeping its content recoverable.
pub fn remove_lesson(db: &mut Connection, id: &str) -> Result<()> {
    let tx = db.transaction().map_err(err)?;
    if tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM jobs WHERE lesson=?1)",
            [id],
            |row| row.get::<_, bool>(0),
        )
        .map_err(err)?
    {
        return Err("课堂正在处理或排队".into());
    }
    if tx
        .execute(
            "INSERT INTO removed_lessons(id, data) SELECT id, data FROM lessons WHERE id=?1",
            [id],
        )
        .map_err(err)?
        != 1
    {
        return Err("找不到该课堂".into());
    }
    tx.execute("DELETE FROM lessons WHERE id=?1", [id])
        .map_err(err)?;
    tx.commit().map_err(err)
}

pub fn restore_removed_lesson(db: &mut Connection, id: &str) -> Result<()> {
    let tx = db.transaction().map_err(err)?;
    if tx
        .execute(
            "INSERT INTO lessons(id, data) SELECT id, data FROM removed_lessons WHERE id=?1",
            [id],
        )
        .map_err(err)?
        != 1
    {
        return Err("找不到该已移除课堂".into());
    }
    tx.execute("DELETE FROM removed_lessons WHERE id=?1", [id])
        .map_err(err)?;
    tx.commit().map_err(err)
}
