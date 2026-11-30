//! 课堂资料的写入与崩溃恢复。
//!
//! 2.1 起资料按内容寻址存放：`objects/sha256/<hash 前2位>/<hash>.<扩展名>`。
//! 路径只由内容决定，所以同一份字节被导入多少次都落在同一个文件上——去重不需要
//! 一张表，路径本身就是索引。旧库 `assets/<kind>/<lesson>/` 下的文件继续按 lesson
//! JSON 里记录的绝对路径可读，本轮不做迁移。
//!
//! 崩溃恢复（`recover_imports`）的契约也随之改变，见该函数的说明。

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
            let name = source
                .file_name()
                .ok_or("无文件名")?
                .to_string_lossy()
                .into_owned();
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
            // 意图先落库，再动磁盘：崩溃后恢复只能靠 (asset, extension) 推出
            // `staging/<asset>.<扩展名>.partial`。内容寻址之后，这是唯一还可推导
            // 的中间路径——正式对象的路径取决于 hash，而 hash 要读完字节才知道。
            db.execute(
                "INSERT INTO source_imports(batch, lesson, asset, extension) VALUES (?1,?2,?3,?4)",
                params![batch, sid, aid, extension],
            )
            .map_err(err)?;
            let asset = import_owned(root, &source, &aid, &name, category, &extension, mode)?;
            append_asset(&mut lesson, asset)?;
        }
        super::mark_notes_dirty(&mut lesson);
        lesson["status"] = json!("待处理");
        let tx = db.transaction().map_err(err)?;
        super::write_lesson(&tx, &lesson)?;

        // 新导入的课必须归属到一个 library，否则 `sync_lesson` 会跳过它——
        // 结果就是新课只存在于 `data` 里，读取路径切到关系表之后要靠回退才看得到。
        // 认领之后立刻同步一次，让新数据从第一天起就是关系形态。
        match super::migrate::ensure_library(&tx, root, "课堂库") {
            Ok(library_id) => {
                tx.execute(
                    "UPDATE lessons SET library_id = ?2 WHERE id = ?1",
                    params![sid, library_id],
                )
                .map_err(err)?;
                super::migrate::sync_lesson(&tx, &lesson)?;
            }
            Err(error) => {
                // 老库没有 `libraries` 表时不该让导入失败：`data` 仍然写好了，
                // 由迁移阶段补上归属。
                eprintln!("导入后认领课堂库失败（{error}），这课暂时只在 data 里");
            }
        }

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

/// 把一个本地文件的字节放进内容寻址对象库，返回写进 lesson JSON 的资产记录。
///
/// 目标路径已存在且大小一致时直接复用，不再写第二份；大小不一致说明库里那份
/// 已经不是这个 hash 的字节，隔离后重新发布。
fn import_owned(
    root: &Path,
    source: &Path,
    aid: &str,
    name: &str,
    category: &str,
    extension: &str,
    mode: Mode,
) -> Result<Value> {
    let staged = stage(root, source, aid, extension, mode)?;
    let target = object_path(root, &staged.hash, extension, true)?;
    let mut storage = "owned";
    if !has_size(&target, staged.size)? {
        // 路径名就是 hash，所以这个位置上的文件若大小不符，它按定义不是这些字节。
        // 隔离（不删除）后重新发布；路径不存在时 quarantine 是空操作。
        quarantine(root, &target)?;
        match fs::hard_link(&staged.file, &target) {
            Ok(()) => {
                // 只有本次真的从原件建立了硬链接，"linked" 才是诚实的描述。
                if !staged.temporary {
                    storage = "linked";
                }
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                // 另一个导入同时发布了同一内容：先到者赢，校验后复用。
                if !has_size(&target, staged.size)? {
                    return Err("对象已存在但大小与内容哈希不符".into());
                }
            }
            Err(error) if !staged.temporary && error.raw_os_error() == Some(17) => {
                // 跨卷：硬链接不可能，回退为复制（与 Sources::Copy 同一路径）。
                return import_owned(root, source, aid, name, category, extension, Mode::Copy);
            }
            Err(error) => return Err(err(error)),
        }
    }
    if staged.temporary {
        fs::remove_file(&staged.file).map_err(err)?;
    }
    Ok(json!({
        "id": aid, "name": name, "kind": category,
        "path": target, "size": staged.size, "sha256": staged.hash, "storage": storage,
    }))
}

struct Staged {
    size: u64,
    hash: String,
    /// 待发布的字节位置：Link 是原件本身，Copy 是 staging 里的临时副本。
    file: PathBuf,
    /// true = 临时副本，发布后删除；false = 原件，不能删。
    temporary: bool,
}

/// 把源文件变成"可发布的字节"。Link 直接指向原件（只读一遍算 hash），
/// Copy 落到 `staging/<asset>.<扩展名>.partial`，写完 sync 再读回算 hash。
fn stage(root: &Path, source: &Path, aid: &str, extension: &str, mode: Mode) -> Result<Staged> {
    if mode == Mode::Link {
        let (size, hash) = fingerprint(source)?;
        return Ok(Staged {
            size,
            hash,
            file: source.to_owned(),
            temporary: false,
        });
    }
    let directory = checked_dir(root, "staging", true)?;
    let partial = directory.join(format!("{aid}.{extension}.partial"));
    let mut input = File::open(source).map_err(err)?;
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
    // 发布前读回算 hash：既拿到路径，也确认落盘的字节就是它们该有的样子。
    let (_, hash) = fingerprint(&partial)?;
    Ok(Staged {
        size,
        hash,
        file: partial,
        temporary: true,
    })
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

/// 清理未完成导入留下的字节。
///
/// 内容寻址之后，正式对象的路径由 hash 决定，而 (lesson, asset, extension) 推不出
/// hash——所以恢复**不再推导正式对象路径**。这不是退让，而是因为按 hash 命名的
/// 对象可能是共享的：另一节课已经提交并引用它，把它隔离走就是删别人的资料。
///
/// 于是恢复只做两件可确定的事：
///
/// 1. 隔离 `staging/<asset>.<扩展名>.partial`——写了一半的临时副本，路径由意图行
///    直接推出，是本轮唯一仍可推导的中间文件。
/// 2. 删除意图行。
///
/// 已发布却没人认领的对象不在这里处理：它是孤儿，由 GC 扫描 `objects/` 后进
/// Dry Run 列表（见 object-artifact-store-2.1.md §3.3、§4），而不是在启动时删。
/// 旧版 `assets/<kind>/<lesson>/<asset>.<扩展名>` 路径下的残留仍按旧规则清理，
/// 因为那些文件从不共享，隔离它们不会伤到别的课堂。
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
        quarantine(root, &staging_partial(root, &asset, &extension)?)?;

        // 旧版布局的残留（升级前崩溃的导入）。这些路径按课堂隔离，从不共享。
        let file = format!("{asset}.{extension}");
        let category = kind(Path::new(&file)).ok_or("导入恢复记录包含未知格式")?;
        let directory = legacy_owned_dir(root, category, &lesson, false)?;
        quarantine(root, &directory.join(format!("{file}.partial")))?;
        // A committed lesson and removal of its intents share one transaction.
        // Incomplete bytes and unclaimed publications are retained for recovery.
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
            quarantine(root, &directory.join(&file))?;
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

/// 内容寻址路径：`objects/sha256/<hash 前2位>/<hash>.<扩展名>`。
///
/// 两级目录是为了让单个目录的文件数降到 1/256（Windows 上目录枚举会明显变慢）。
/// 唯一标识永远是 hash 部分；扩展名只是为了让用户直接打开文件时不困惑，因此
/// 去重的粒度是 (hash, 扩展名)——同一份字节换个扩展名导入会得到两个对象。
///
/// ponytail: 复用只比大小、不重算 hash。内容被外部工具改坏且大小恰好不变时不会
/// 被发现；等 GC / 校验 PR 落地时把这里换成首尾抽样校验（§6.2）。
fn object_path(root: &Path, hash: &str, extension: &str, create: bool) -> Result<PathBuf> {
    let shard = hash.get(..2).ok_or("无效内容哈希")?;
    let target = root
        .join("objects")
        .join("sha256")
        .join(shard)
        .join(format!("{hash}.{extension}"));
    check_path_length(&target)?;
    if create {
        let objects = checked_dir(root, "objects", true)?;
        let sha256 = checked_dir(&objects, "sha256", true)?;
        checked_dir(&sha256, shard, true)?;
    }
    Ok(target)
}

/// Win32 传统路径上限是 260 个 UTF-16 单元。库本身放在很深的目录里时会逼近它，
/// 与其让硬链接返回一句系统错误，不如提前说清楚该怎么办（§3.4）。
fn check_path_length(path: &Path) -> Result<()> {
    let length = path.to_string_lossy().encode_utf16().count();
    if length > 240 {
        return Err(format!(
            "对象路径过长（{length} 个字符），请把课堂库放到更浅的目录：{}",
            path.display()
        ));
    }
    Ok(())
}

/// 本轮写入留下的中间文件路径。恢复只能靠 (asset, extension) 推它。
fn staging_partial(root: &Path, asset: &str, extension: &str) -> Result<PathBuf> {
    let directory = checked_dir(root, "staging", false)?;
    Ok(directory.join(format!("{asset}.{extension}.partial")))
}

fn has_size(path: &Path, size: u64) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file() || super::library_backup::is_link(&metadata) {
                return Err(format!("对象路径不是普通文件：{}", path.display()));
            }
            Ok(metadata.len() == size)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(err(error)),
    }
}

/// 旧版按课堂分目录的路径。只为清理升级前遗留的导入意图保留，
/// 新写入一律走 `object_path`。
fn legacy_owned_dir(root: &Path, category: &str, lesson: &str, create: bool) -> Result<PathBuf> {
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

    fn lesson_assets(db: &Connection, id: &str) -> Vec<Value> {
        let raw: String = db
            .query_row("SELECT data FROM lessons WHERE id=?1", [id], |row| row.get(0))
            .expect("读取课堂");
        let lesson: Value = serde_json::from_str(&raw).expect("解析课堂");
        lesson["assets"].as_array().cloned().unwrap_or_default()
    }

    fn only_lesson(db: &Connection) -> String {
        db.query_row("SELECT id FROM lessons LIMIT 1", [], |row| row.get(0))
            .expect("读取课堂 id")
    }

    fn import_copy(root: &Path, db: &mut Connection, source: &Path) -> String {
        import_files(
            root,
            db,
            None,
            "C".into(),
            "T".into(),
            "2026-01-01".into(),
            Sources::Copy(vec![source.to_owned()]),
        )
        .expect("导入")
    }

    /// 对象库里的全部文件（两级目录展开）。
    fn object_files(root: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let shards = match fs::read_dir(root.join("objects/sha256")) {
            Ok(shards) => shards,
            Err(_) => return found,
        };
        for shard in shards.flatten() {
            for entry in fs::read_dir(shard.path()).into_iter().flatten().flatten() {
                if entry.path().is_file() {
                    found.push(entry.path());
                }
            }
        }
        found
    }

    fn intents(db: &Connection) -> usize {
        db.query_row("SELECT COUNT(*) FROM source_imports", [], |row| row.get(0))
            .expect("统计意图")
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

        let assets = lesson_assets(&db, &only_lesson(&db));
        assert_eq!(assets.len(), 1);
        // 同卷必须真的链接成功；跨卷会回退成 "owned"，那是降级不是失败，
        // 但在测试机的临时目录里两者同卷，所以这里应当严格是 linked。
        assert_eq!(
            assets[0]["storage"], "linked",
            "同卷导入应当是硬链接，实际 {}",
            assets[0]["storage"]
        );

        let stored = PathBuf::from(assets[0]["path"].as_str().expect("路径"));
        let hash = assets[0]["sha256"].as_str().expect("哈希");
        assert_eq!(
            stored.file_name().expect("文件名").to_string_lossy(),
            format!("{hash}.mp3"),
            "对象路径的文件名必须是内容哈希"
        );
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
        let id = import_copy(&root, &mut db, &source);

        let assets = lesson_assets(&db, &id);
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

    #[test]
    fn the_same_bytes_from_two_different_files_become_one_object() {
        let root = scratch();
        let first = root.join("lecture.mp3");
        let second = root.join("lecture-copy.mp3");
        let bytes = vec![11u8; 5000];
        fs::write(&first, &bytes).expect("写入第一份");
        fs::write(&second, &bytes).expect("写入第二份");

        let mut db = library(&root);
        let a = import_copy(&root, &mut db, &first);
        let b = import_copy(&root, &mut db, &second);

        let objects = object_files(&root);
        assert_eq!(objects.len(), 1, "同一内容只应存一份，实际 {objects:?}");
        let left = PathBuf::from(lesson_assets(&db, &a)[0]["path"].as_str().expect("路径"));
        let right = PathBuf::from(lesson_assets(&db, &b)[0]["path"].as_str().expect("路径"));
        assert_eq!(left, right, "两个资产必须指向同一个对象");
        assert_eq!(left, objects[0], "对象路径必须是内容寻址路径");
        assert_eq!(fs::read(&left).expect("读对象"), bytes);
        assert_eq!(intents(&db), 0, "成功导入不应留下意图行");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn two_lessons_share_one_object_file() {
        let root = scratch();
        let source = root.join("lecture.mp3");
        fs::write(&source, vec![13u8; 4096]).expect("写入源文件");

        let mut db = library(&root);
        let a = import_copy(&root, &mut db, &source);
        let b = import_copy(&root, &mut db, &source);
        assert_ne!(a, b, "两次导入应当是两节课");

        let objects = object_files(&root);
        assert_eq!(objects.len(), 1, "两节课共享同一份字节，实际 {objects:?}");
        let first = lesson_assets(&db, &a);
        let second = lesson_assets(&db, &b);
        assert_eq!(first[0]["path"], second[0]["path"]);
        assert_eq!(first[0]["sha256"], second[0]["sha256"]);
        assert_ne!(first[0]["id"], second[0]["id"], "asset id 不改，改的只是指向");
        assert_eq!(
            fs::read(objects[0].as_path()).expect("读对象"),
            vec![13u8; 4096]
        );

        fs::remove_dir_all(&root).ok();
    }

    /// 应用默认走 `Sources::Link`，所以重复导入最常见的形态是"同一文件链两次"。
    #[test]
    fn linking_the_same_file_twice_reuses_the_object() {
        let root = scratch();
        let source = root.join("lecture.mp3");
        fs::write(&source, vec![17u8; 4096]).expect("写入源文件");

        let mut db = library(&root);
        let a = import_files(
            &root,
            &mut db,
            None,
            "C".into(),
            "T".into(),
            "2026-01-01".into(),
            Sources::Link(vec![source.clone()]),
        )
        .expect("第一次链接导入");
        let b = import_files(
            &root,
            &mut db,
            None,
            "C".into(),
            "T2".into(),
            "2026-01-02".into(),
            Sources::Link(vec![source]),
        )
        .expect("第二次链接导入");

        assert_eq!(object_files(&root).len(), 1, "同一内容只能有一个对象");
        let first = lesson_assets(&db, &a);
        let second = lesson_assets(&db, &b);
        assert_eq!(first[0]["path"], second[0]["path"]);
        assert_eq!(first[0]["storage"], "linked");
        // 第二次没有建立新的链接关系，只是复用了已有对象，所以不该声称 linked；
        // 对象本身仍可能是某次复制进来的副本，声称 linked 会误导换版本检测。
        assert_eq!(second[0]["storage"], "owned");

        fs::remove_dir_all(&root).ok();
    }

    /// 对象路径名就是 hash，因此"同路径但大小不符"只有一个解释：那份文件坏了。
    #[test]
    fn a_corrupt_object_at_the_hash_path_is_set_aside_and_republished() {
        let root = scratch();
        let source = root.join("lecture.mp3");
        let bytes = vec![21u8; 3000];
        fs::write(&source, &bytes).expect("写入源文件");
        let mut db = library(&root);
        let first = import_copy(&root, &mut db, &source);
        let object = PathBuf::from(
            lesson_assets(&db, &first)[0]["path"]
                .as_str()
                .expect("路径")
                .to_owned(),
        );
        fs::write(&object, b"broken").expect("破坏对象");

        let second = import_copy(&root, &mut db, &source);

        assert_eq!(fs::read(&object).expect("读对象"), bytes, "必须重新发布正确字节");
        assert_eq!(
            PathBuf::from(
                lesson_assets(&db, &second)[0]["path"]
                    .as_str()
                    .expect("路径")
            ),
            object
        );
        assert_eq!(
            fs::read_dir(root.join(".source-recovery"))
                .expect("恢复目录")
                .count(),
            1,
            "坏掉的那份应当被隔离而不是删除"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_path_deep_enough_to_breach_the_win32_limit_is_refused_early() {
        let short = Path::new("C:\\lib\\objects\\sha256\\ab\\abc.mp3");
        assert!(check_path_length(short).is_ok());
        let deep = PathBuf::from(format!("C:\\{}\\abc.mp3", "d".repeat(250)));
        let error = check_path_length(&deep).expect_err("超长路径必须提前报错");
        assert!(error.contains("路径过长"), "实际错误：{error}");
        assert!(error.contains("更浅的目录"), "错误要说清怎么办：{error}");
    }

    #[test]
    fn recovery_clears_staging_partials_and_never_touches_published_objects() {
        let root = scratch();
        let kept = root.join("kept.mp3");
        fs::write(&kept, vec![4u8; 2048]).expect("写入源文件");
        let mut db = library(&root);
        let id = import_copy(&root, &mut db, &kept);
        let published = PathBuf::from(
            lesson_assets(&db, &id)[0]["path"]
                .as_str()
                .expect("路径")
                .to_owned(),
        );

        // 模拟一个被强杀的导入：意图已落库，staging 里写了半截。
        let asset = Uuid::new_v4().to_string();
        let staging = staging_partial(&root, &asset, "mp3").expect("推导中间路径");
        fs::create_dir_all(staging.parent().expect("staging 目录")).expect("建 staging");
        fs::write(&staging, b"half written").expect("写半截");
        db.execute(
            "INSERT INTO source_imports(batch, lesson, asset, extension) VALUES (?1,?2,?3,'mp3')",
            params![Uuid::new_v4().to_string(), id, asset],
        )
        .expect("登记意图");

        recover_source_imports(&root, &db).expect("恢复一次");
        recover_source_imports(&root, &db).expect("恢复是幂等的");

        assert!(!staging.exists(), "写了一半的 staging 文件必须被移走");
        assert_eq!(intents(&db), 0, "意图行必须清空");
        assert!(published.is_file(), "已发布的对象不允许被恢复流程动到");
        assert_eq!(fs::read(&published).expect("读对象"), vec![4u8; 2048]);
        assert_eq!(
            fs::read_dir(root.join(".source-recovery"))
                .expect("恢复目录")
                .count(),
            1
        );

        fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod import_to_tables {
    use super::*;
    use crate::schema;
    use serde_json::Value;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("import-tables-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("临时目录");
        dir
    }

    /// 新导入的课必须从第一天起就是关系形态，而不是等到下一次迁移。
    ///
    /// 之前 `save` 只写 `data`，`library_id` 为空，`sync_lesson` 跳过——结果读取
    /// 路径切到关系表之后，新课要靠「未迁移回退」才看得到。那是一个不会报错的
    /// 缺口：功能正常，只是数据一直在旧形态里。
    #[test]
    fn a_new_import_lands_in_the_relational_tables() {
        let root = scratch();
        let source = root.join("lecture.mp3");
        fs::write(&source, vec![6u8; 2048]).expect("源文件");

        let mut db = Connection::open(root.join("test.db")).expect("库");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("schema");

        let id = import_files(
            &root,
            &mut db,
            None,
            "C".into(),
            "T".into(),
            "2026-01-01".into(),
            Sources::Link(vec![source]),
        )
        .expect("导入");

        // 归属：没有 library_id 就没有关系形态。
        let library_id: Option<String> = db
            .query_row("SELECT library_id FROM lessons WHERE id = ?1", [&id], |r| r.get(0))
            .expect("读 library_id");
        assert!(library_id.is_some(), "新导入的课必须归属一个 library");
        assert_eq!(library_id.unwrap().len() > 0, true);

        // 资料与对象都落库了。
        let assets: i64 = db
            .query_row("SELECT count(*) FROM lesson_assets WHERE lesson_id = ?1", [&id], |r| r.get(0))
            .expect("lesson_assets");
        assert_eq!(assets, 1, "资料关联应当写进 lesson_assets");

        let objects: i64 = db
            .query_row("SELECT count(*) FROM objects", [], |r| r.get(0))
            .expect("objects");
        assert_eq!(objects, 1, "内容应当登记为对象");

        // 关系表能独立还原这节课：把 data 清空后仍然读得出来。
        let before: Value = serde_json::from_str(
            &db.query_row("SELECT data FROM lessons WHERE id = ?1", [&id], |r| r.get::<_, String>(0))
                .expect("data"),
        )
        .expect("解析");

        db.execute("UPDATE lessons SET data = '{}' WHERE id = ?1", [&id])
            .expect("清空 data");

        let assembled = crate::assemble::assemble(&db, &id).expect("拼装").0;
        assert_eq!(
            assembled["assets"].as_array().map(|a| a.len()),
            Some(1),
            "清空 data 后仍应从表里读到资料"
        );
        let _ = before;

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn importing_twice_into_the_same_library_reuses_it() {
        let root = scratch();
        let a = root.join("a.mp3");
        let b = root.join("b.mp3");
        fs::write(&a, vec![1u8; 512]).unwrap();
        fs::write(&b, vec![2u8; 512]).unwrap();

        let mut db = Connection::open(root.join("test.db")).expect("库");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("schema");

        import_files(&root, &mut db, None, "C".into(), "T1".into(), "2026-01-01".into(),
                     Sources::Link(vec![a])).expect("第一次");
        import_files(&root, &mut db, None, "C".into(), "T2".into(), "2026-01-02".into(),
                     Sources::Link(vec![b])).expect("第二次");

        let libraries: i64 = db
            .query_row("SELECT count(*) FROM libraries", [], |r| r.get(0))
            .expect("libraries");
        assert_eq!(libraries, 1, "同一个库根只应产生一行 library");

        fs::remove_dir_all(&root).ok();
    }
}
