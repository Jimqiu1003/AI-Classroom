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
    /// 完整复制进课堂库。
    Copy(Vec<PathBuf>),
    /// 只记录外部路径，文件不进库（断链风险由调用方承担）。
    Reference(Vec<PathBuf>),
    /// 优先硬链接：同卷零拷贝，且**删掉原文件不影响库内那份**——两者是同一个
    /// inode，引用计数减到 1 之前数据都在。跨卷时自动回退为复制。
    ///
    /// 代价：原文件与库内副本是同一份数据，就地修改原文件会同时改掉库内版本。
    /// 因此导入时记录了 sha256，读取时可据此发现变化。
    Link(Vec<PathBuf>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Copy,
    Reference,
    Link,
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
    let (paths, mode) = match sources {
        Sources::Copy(paths) => (paths, Mode::Copy),
        Sources::Reference(paths) => (paths, Mode::Reference),
        Sources::Link(paths) => (paths, Mode::Link),
    };
    let reference = mode == Mode::Reference;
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

            // 硬链接路径：先算 hash（顺便拿到大小），再直接链接到源文件的 inode。
            // 跨卷时 Windows 返回 ERROR_NOT_SAME_DEVICE(17)，落到下面的复制流程。
            if mode == Mode::Link {
                let (size, hash) = fingerprint(&source)?;
                match fs::hard_link(source.as_path(), &dest) {
                    Ok(()) => {
                        append_asset(
                            &mut lesson,
                            json!({
                                "id": aid, "name": name, "kind": category, "path": dest,
                                "size": size, "sha256": hash, "storage": "linked",
                            }),
                        )?;
                        continue;
                    }
                    Err(error) if error.raw_os_error() == Some(17) => {
                        // 跨卷：无法硬链接，静默回退到复制。行为与 Sources::Copy 一致，
                        // 代价是占用空间，不是正确性问题。
                    }
                    Err(error) => return Err(err(error)),
                }
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("classroom-source-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    fn library(root: &Path) -> Connection {
        let mut db = Connection::open(root.join("test.db")).expect("打开库");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("migrate");
        db
    }

    fn lesson_assets(db: &Connection) -> Vec<Value> {
        let raw: String = db
            .query_row("SELECT data FROM lessons LIMIT 1", [], |row| row.get(0))
            .expect("读取课堂");
        let lesson: Value = serde_json::from_str(&raw).expect("解析课堂");
        lesson["assets"].as_array().cloned().unwrap_or_default()
    }

    #[test]
    fn a_link_import_marks_the_asset_linked_and_survives_deleting_the_source() {
        let root = scratch();
        let source = root.join("lecture.mp3");
        let bytes = vec![7u8; 8192];
        fs::write(&source, &bytes).expect("写入源文件");

        let mut db = library(&root);
        import_files(
            &root,
            &mut db,
            None,
            "C".into(),
            "T".into(),
            "2026-01-01".into(),
            Sources::Link(vec![source.clone()]),
        )
        .expect("链接导入");

        let assets = lesson_assets(&db);
        assert_eq!(assets.len(), 1);
        // 同卷必须真的链接成功；跨卷会回退成 "owned"，那是降级不是失败，
        // 但在测试机的临时目录里两者同卷，所以这里应当严格是 linked。
        assert_eq!(
            assets[0]["storage"], "linked",
            "同卷导入应当是硬链接，实际 {}",
            assets[0]["storage"]
        );

        let stored = PathBuf::from(assets[0]["path"].as_str().expect("路径"));
        assert!(stored.is_file(), "库内文件应当存在");
        assert_eq!(fs::read(&stored).expect("读库内文件"), bytes);

        // 关键行为：删掉原文件后，库内那份仍然可读——这正是硬链接相对"路径引用"
        // 的优势，也是剪辑软件丢媒体的根因。
        fs::remove_file(&source).expect("删除源文件");
        assert!(stored.is_file(), "删源文件后库内副本必须仍在");
        assert_eq!(fs::read(&stored).expect("再读库内文件").len(), 8192);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_copy_import_stays_owned_and_is_independent_of_the_source() {
        let root = scratch();
        let source = root.join("lecture.mp3");
        fs::write(&source, vec![3u8; 4096]).expect("写入源文件");

        let mut db = library(&root);
        import_files(
            &root,
            &mut db,
            None,
            "C".into(),
            "T".into(),
            "2026-01-01".into(),
            Sources::Copy(vec![source.clone()]),
        )
        .expect("复制导入");

        let assets = lesson_assets(&db);
        assert_eq!(assets[0]["storage"], "owned");

        let stored = PathBuf::from(assets[0]["path"].as_str().expect("路径"));
        // 复制不共享 inode：改源文件不会影响库内副本。
        fs::write(&source, vec![9u8; 4096]).expect("改写源文件");
        assert_eq!(fs::read(&stored).expect("读库内文件"), vec![3u8; 4096]);

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_emptied_file_is_refused_before_anything_is_written() {
        let root = scratch();
        let source = root.join("empty.mp3");
        fs::write(&source, b"").expect("写入空文件");

        let mut db = library(&root);
        let outcome = import_files(
            &root,
            &mut db,
            None,
            "C".into(),
            "T".into(),
            "2026-01-01".into(),
            Sources::Link(vec![source]),
        );
        assert!(outcome.is_err(), "空文件应当被拒绝");

        fs::remove_dir_all(&root).ok();
    }
}
