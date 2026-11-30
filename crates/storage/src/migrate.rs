//! 从 v4 的「整课 JSON」迁移到 Schema 5 的关系模型。
//!
//! 对应 `docs/architecture/legacy-migration-2.1.md` 的 Phase 3–6。Phase 1（盘点）与
//! Phase 2（建表）在别处：前者是只读检查，后者由 `schema.rs` 的迁移完成。
//!
//! # 为什么分步提交
//!
//! 一次迁移 4 节课很轻松，但库里可能有几百节。把 Phase 3–6 拆成可重入的步骤，
//! 每一步成功就写一行 `storage_operations`，中断后从断点继续，而不是从头再来。
//!
//! # 可重入
//!
//! 每一步都先检查「是否已经做过」再动手：
//! - Phase 3：`libraries` 已有 `root_path` 匹配的行就复用；
//! - Phase 4：`lessons` 的列已存在就跳过 `ALTER`；
//! - Phase 5：`assets` 已有同 id 就跳过；
//! - Phase 6：目标对象已存在且大小一致就只删源。
//!
//! # 不做什么
//!
//! 不删旧数据。`lessons.data` 原样复制进 `legacy_json`，旧列与旧目录都保留，
//! 直到 Contract 阶段（见迁移文档）。本模块结束后，v4 的读取路径仍然可用。

use super::{err, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// 迁移结果。每一项都是实际写入的行数，不是"尝试过的"。
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct MigrationReport {
    pub library_id: String,
    pub courses_created: usize,
    pub lessons_expanded: usize,
    pub assets_created: usize,
    pub objects_created: usize,
    pub files_moved: usize,
    pub bytes_moved: u64,
    pub notes_migrated: usize,
    pub transcript_segments: usize,
    pub speaker_segments: usize,
    pub summaries: usize,
    pub stage_runs: usize,
    pub whole_results: usize,
    /// 无法自动处理的情况。非空意味着迁移**不完整**，调用方要展示给用户。
    pub warnings: Vec<String>,
}

/// 一次迁移的全部中间状态，便于失败时报告停在哪。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Library,
    Courses,
    Lessons,
    Assets,
    Objects,
    Notes,
    Transcript,
    Summary,
    Runs,
    WholeResults,
}

impl Phase {
    fn id(self) -> &'static str {
        match self {
            Phase::Library => "phase-3-library",
            Phase::Courses => "phase-4-courses",
            Phase::Lessons => "phase-4-lessons",
            Phase::Assets => "phase-5-assets",
            Phase::Objects => "phase-6-objects",
            Phase::Notes => "phase-7-notes",
            Phase::Transcript => "phase-7-transcript",
            Phase::Summary => "phase-7-summary",
            Phase::Runs => "phase-8-runs",
            Phase::WholeResults => "phase-9-whole-results",
        }
    }
}

/// 执行 Phase 3–6。
///
/// `dry_run` 为真时只读：统计会做什么，不写任何行、不移动任何文件。
/// 这是给 UI 的「预览」用的，也是首次在真实库上运行前的安全检查。
pub fn migrate_library(
    db: &mut Connection,
    root: &Path,
    library_name: &str,
    dry_run: bool,
) -> Result<MigrationReport> {
    let mut report = MigrationReport::default();

    if !dry_run {
        db.execute_batch("PRAGMA foreign_keys = OFF").map_err(err)?;
    }

    let outcome = (|| -> Result<()> {
        let library_id = phase_library(db, root, library_name, dry_run, &mut report)?;
        report.library_id = library_id.clone();
        phase_removed(db, &library_id, dry_run)?;
        phase_courses(db, &library_id, dry_run, &mut report)?;
        phase_lessons(db, &library_id, dry_run, &mut report)?;
        phase_assets(db, &library_id, dry_run, &mut report)?;
        phase_objects(db, root, &library_id, dry_run, &mut report)?;
        phase_notes(db, dry_run, &mut report)?;
        phase_transcript(db, dry_run, &mut report)?;
        phase_summary(db, dry_run, &mut report)?;
        phase_runs(db, dry_run, &mut report)?;
        phase_whole_results(db, dry_run, &mut report)?;
        Ok(())
    })();

    if !dry_run {
        db.execute_batch("PRAGMA foreign_keys = ON").map_err(err)?;
    }
    outcome?;
    Ok(report)
}

// ---------------------------------------------------------------- Phase 3

/// 登记 Library。已有同 `root_path` 的行就复用，不重复建。
fn phase_library(
    db: &Connection,
    root: &Path,
    name: &str,
    dry_run: bool,
    _report: &mut MigrationReport,
) -> Result<String> {
    let root_text = normalized_root(root);

    let existing: Option<String> = db
        .query_row(
            "SELECT id FROM libraries WHERE root_path = ?1",
            [&root_text],
            |row| row.get(0),
        )
        .optional()
        .map_err(err)?;

    if let Some(id) = existing {
        return Ok(id);
    }

    let id = Uuid::new_v4().to_string();
    if dry_run {
        return Ok(id);
    }

    db.execute(
        "INSERT INTO libraries(id, name, root_path, state) VALUES(?1, ?2, ?3, 'online')",
        params![id, name, root_text],
    )
    .map_err(err)?;
    checkpoint(db, Phase::Library, &id)?;
    Ok(id)
}

/// 确保 `root` 对应的 library 行存在，返回它的 id。
///
/// 新导入的课曾经因此进不了关系表：`save` 写 `data`，但 `lessons.library_id` 是
/// 空的，`sync_lesson` 只能跳过。修法是导入时就把 library 认下来——这不是"顺手
/// 补一句"，而是让渐进迁移真正收敛：新数据一进来就该是关系形态。
///
/// 可重入：同一 `root_path` 只产生一行。
pub fn ensure_library(db: &Connection, root: &Path, name: &str) -> Result<String> {
    let root_text = normalized_root(root);

    if let Some(id) = db
        .query_row(
            "SELECT id FROM libraries WHERE root_path = ?1",
            [&root_text],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(err)?
    {
        return Ok(id);
    }

    let id = Uuid::new_v4().to_string();
    db.execute(
        "INSERT INTO libraries(id, name, root_path, state) VALUES(?1, ?2, ?3, 'online')",
        params![id, name, root_text],
    )
    .map_err(err)?;
    Ok(id)
}

/// 给已删除的课堂补上 library 归属。
///
/// `removed_lessons` 是库内数据，所以它们属于当前库——旧结构里没有这一列，
/// 但库里只有这一个库，归属是确定的，不是猜的。
fn phase_removed(db: &Connection, library_id: &str, dry_run: bool) -> Result<usize> {
    if dry_run {
        let n: i64 = db
            .query_row(
                "SELECT count(*) FROM removed_lessons WHERE library_id IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);
        return Ok(n as usize);
    }
    let changed = db
        .execute(
            "UPDATE removed_lessons SET library_id = ?1 WHERE library_id IS NULL",
            [library_id],
        )
        .map_err(err)?;
    Ok(changed)
}

/// 把库根规范成可以直接比较、也能给人看的字符串。
///
/// `canonicalize()` 在 Windows 上返回 `\\?\C:\...` 长路径前缀。同一个目录，
/// 一次带前缀一次不带，字符串就永远不相等——`libraries.root_path` 的匹配会失效，
/// 于是同一个库被登记两遍。这里去掉前缀，统一成普通绝对路径。
fn normalized_root(root: &Path) -> String {
    let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let text = canonical.to_string_lossy().to_string();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
}

// ---------------------------------------------------------------- Phase 4a

/// `courses` 的主键在 v4 是 `name`，在 2.1 是 `id`——无法 `ALTER`，只能重建。
///
/// 顺序很重要：先建新表并迁数据，再让 `lessons.course_id` 指向新 id，
/// 最后才删旧表改名。中途任一步失败，旧表都还在。
fn phase_courses(
    db: &Connection,
    library_id: &str,
    dry_run: bool,
    report: &mut MigrationReport,
) -> Result<()> {
    let old_courses: Vec<String> = {
        let mut stmt = db
            .prepare("SELECT name FROM courses ORDER BY name")
            .map_err(err)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(err)?;
        rows
    };

    // 可重入判断看**结果**而不是中间表：`courses` 已经有 `id` 列，说明改名做过了。
    //
    // 不能只看 `courses_v5` 是否存在——那只能判断「建了新表」，判断不了「删了旧表」；
    // 上一次在上一步之后崩溃，就会留下两张表，那时这里必须继续往下做。
    let renamed: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('courses') WHERE name = 'id')",
            [],
            |row| row.get(0),
        )
        .map_err(err)?;

    if renamed {
        report.courses_created = db
            .query_row("SELECT count(*) FROM courses", [], |row| row.get::<_, i64>(0))
            .map_err(err)? as usize;
        return Ok(());
    }

    let has_staging: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='courses_v5')",
            [],
            |row| row.get(0),
        )
        .map_err(err)?;
    if has_staging {
        // 上次建了新表但没来得及改名。数据已在 `courses_v5` 里，直接走改名。
        let _ = db.execute_batch("DROP TRIGGER IF EXISTS lesson_course");
        db.execute_batch(
            "DROP TABLE courses;
             ALTER TABLE courses_v5 RENAME TO courses;",
        )
        .map_err(err)?;
        report.courses_created = db
            .query_row("SELECT count(*) FROM courses", [], |row| row.get::<_, i64>(0))
            .map_err(err)? as usize;
        checkpoint(db, Phase::Courses, &report.courses_created.to_string())?;
        return Ok(());
    }

    report.courses_created = old_courses.len();
    if dry_run {
        return Ok(());
    }

    db.execute_batch(
        "CREATE TABLE courses_v5 (
             id          TEXT PRIMARY KEY,
             library_id  TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
             name        TEXT NOT NULL,
             created_at  TEXT NOT NULL DEFAULT (datetime('now')),
             UNIQUE (library_id, name)
         );
         CREATE INDEX courses_v5_library ON courses_v5(library_id);",
    )
    .map_err(err)?;

    for name in &old_courses {
        db.execute(
            "INSERT INTO courses_v5(id, library_id, name) VALUES(?1, ?2, ?3)",
            params![Uuid::new_v4().to_string(), library_id, name],
        )
        .map_err(err)?;
    }

    // 完成重建：删旧表，新表改名接管。这是设计文档 Phase 4 要求的最后一步，
    // 不做的话库里会同时存在 `courses(name)` 与 `courses_v5(id, ...)` 两张表——
    // 读哪张取决于谁在写代码，那是最糟的状态。
    //
    // `lessons.course_id` 指向 `courses_v5`；SQLite 3.25+ 的 RENAME 会自动改写
    // 外键引用，所以改名之后关联仍然成立。
    // `lesson_course` 是 v1 的触发器：`AFTER INSERT ON lessons` 时把
    // `json_extract(NEW.data,'$.course')` 单值插进 `courses(name)`。
    //
    // 两处都会坏事：一是它引用 `courses`，DROP 时立刻报
    // "error in trigger lesson_course: no such table"；二是改名后 `courses` 有 4 列，
    // 单值 INSERT 会因列数不符而失败。它属于旧模型——新模型由 `sync_lesson`
    // 按 `course_id` 维护，不需要触发器。
    let _ = db.execute_batch("DROP TRIGGER IF EXISTS lesson_course");

    db.execute_batch(
        "DROP TABLE courses;
         ALTER TABLE courses_v5 RENAME TO courses;",
    )
    .map_err(err)?;

    checkpoint(db, Phase::Courses, &report.courses_created.to_string())?;
    Ok(())
}

// ---------------------------------------------------------------- Phase 4b

/// `lessons` 需要的列。v4 只有 `id` 和 `data`。
///
/// 这些是**结构**，所以由 `schema.rs` 的 v6 迁移负责添加；`phase_lessons` 只负责
/// 填数据。两者分开的原因：只跑 Schema 迁移（例如新导入的库）也必须拿到完整表结构，
/// 否则 `sync_lesson` 会撞 `no such column: library_id`。
pub(crate) const LESSON_COLUMNS: &[(&str, &str)] = &[
    ("library_id", "TEXT"),
    ("course_id", "TEXT"),
    ("title", "TEXT"),
    ("lesson_date", "TEXT"),
    ("status", "TEXT"),
    ("active_step", "TEXT"),
    ("summary_version", "INTEGER NOT NULL DEFAULT 0"),
    ("summary_dirty", "INTEGER NOT NULL DEFAULT 0"),
    ("legacy_json", "TEXT"),
    ("created_at", "TEXT"),
    ("updated_at", "TEXT"),
];

fn phase_lessons(
    db: &Connection,
    library_id: &str,
    dry_run: bool,
    report: &mut MigrationReport,
) -> Result<()> {
    let existing = columns_of(db, "lessons")?;

    let lessons: Vec<(String, String)> = {
        let mut stmt = db
            .prepare("SELECT id, data FROM lessons ORDER BY id")
            .map_err(err)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(err)?;
        rows
    };
    report.lessons_expanded = lessons.len();
    if dry_run {
        return Ok(());
    }

    // 加列。SQLite 没有 ADD COLUMN IF NOT EXISTS，只能先查再改。
    for (name, kind) in LESSON_COLUMNS {
        if existing.iter().any(|column| column == name) {
            continue;
        }
        db.execute_batch(&format!("ALTER TABLE lessons ADD COLUMN {name} {kind}"))
            .map_err(err)?;
    }

    // 从 JSON 填充。`legacy_json` 保留原始 data，一字不改。
    for (id, data) in &lessons {
        let parsed: Value = serde_json::from_str(data).map_err(|e| format!("{id}: {e}"))?;
        let course_name = parsed["course"].as_str().unwrap_or("");
        let course_id: Option<String> = db
            // `phase_courses` 已经完成改名，这里读的是最终表。
            .query_row("SELECT id FROM courses WHERE name=?1", [course_name], |row| {
                row.get(0)
            })
            .optional()
            .map_err(err)?;
        if course_id.is_none() && !course_name.is_empty() {
            report
                .warnings
                .push(format!("课堂 {id} 的课程「{course_name}」在 courses 里找不到"));
        }

        // Schema 6 的列：`edits` / `history` 结构由前端决定，整体存 JSON，
        // 等它们长出稳定形状再拆表。
        let object_json = |key: &str| -> Option<String> {
            parsed
                .get(key)
                .filter(|v| !v.is_null())
                .map(|v| v.to_string())
        };

        db.execute(
            "UPDATE lessons SET
                 library_id = ?2,
                 course_id = ?3,
                 title = ?4,
                 lesson_date = ?5,
                 status = ?6,
                 active_step = ?7,
                 summary_version = ?8,
                 summary_dirty = ?9,
                 legacy_json = ?10,
                 archived_at = ?11,
                 llm_route_json = ?12,
                 summary_created_at = ?13,
                 summary_sources_json = ?14,
                 edits_json = ?15,
                 history_json = ?16,
                 created_at = COALESCE(created_at, datetime('now')),
                 updated_at = COALESCE(updated_at, datetime('now'))
             WHERE id = ?1",
            params![
                id,
                library_id,
                course_id,
                parsed["title"].as_str().unwrap_or("未命名课堂"),
                parsed["date"].as_str(),
                parsed["status"].as_str().unwrap_or("完成"),
                parsed["active_step"].as_str(),
                parsed["summary_version"].as_u64().unwrap_or(0) as i64,
                parsed["summary_dirty"].as_bool().unwrap_or(false) as i64,
                data,
                parsed["archived_at"].as_str(),
                object_json("llm_route"),
                parsed["summary_created_at"].as_str(),
                object_json("summary_sources"),
                object_json("edits"),
                object_json("history"),
            ],
        )
        .map_err(err)?;
    }

    checkpoint(db, Phase::Lessons, &report.lessons_expanded.to_string())?;
    Ok(())
}

// ---------------------------------------------------------------- Phase 5

/// 从每节课 JSON 的 `assets[]` 建 `objects` / `assets` / `asset_versions` /
/// `lesson_assets`。
///
/// 同一份内容（sha256 相同）只产生一个 `objects` 行，但每份资料各有自己的
/// `assets` 行——`assets.id` 沿用旧 asset id，不能重新生成。
fn phase_assets(
    db: &Connection,
    library_id: &str,
    dry_run: bool,
    report: &mut MigrationReport,
) -> Result<()> {
    let source_column = if dry_run { "data" } else { "legacy_json" };
    let lessons: Vec<(String, String)> = {
        let mut stmt = db
            .prepare(&format!(
                "SELECT id, {source_column} FROM lessons WHERE {source_column} IS NOT NULL"
            ))
            .map_err(err)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(err)?;
        rows
    };

    let mut objects: BTreeSet<String> = BTreeSet::new();
    let mut assets_planned: BTreeSet<String> = BTreeSet::new();

    for (lesson_id, raw) in &lessons {
        let parsed: Value = serde_json::from_str(raw).map_err(|e| format!("{lesson_id}: {e}"))?;
        let approved: BTreeSet<String> = parsed["approved_assets"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();

        for (ordinal, asset) in parsed["assets"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .enumerate()
        {
            let Some(id) = asset["id"].as_str() else { continue };
            let sha = asset["sha256"].as_str().unwrap_or("");
            let size = asset["size"].as_u64().unwrap_or(0);
            if sha.len() != 64 {
                report.warnings.push(format!("资料 {id} 缺少有效 sha256，跳过"));
                continue;
            }
            objects.insert(sha.to_string());
            assets_planned.insert(id.to_string());

            if dry_run {
                continue;
            }

            db.execute(
                "INSERT OR IGNORE INTO objects(sha256, byte_size, media_kind)
                 VALUES(?1, ?2, ?3)",
                params![sha, size as i64, asset["kind"].as_str().unwrap_or("other")],
            )
            .map_err(err)?;

            let exists: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM assets WHERE id=?1)",
                    [id],
                    |row| row.get(0),
                )
                .map_err(err)?;
            if !exists {
                db.execute(
                    "INSERT INTO assets(id, library_id, display_name, media_kind, current_sha)
                     VALUES(?1, ?2, ?3, ?4, ?5)",
                    params![
                        id,
                        library_id,
                        asset["name"].as_str().unwrap_or("未命名资料"),
                        asset["kind"].as_str().unwrap_or("other"),
                        sha
                    ],
                )
                .map_err(err)?;
                db.execute(
                    "INSERT INTO asset_versions(asset_id, object_sha, reason)
                     VALUES(?1, ?2, 'import')",
                    params![id, sha],
                )
                .map_err(err)?;
            }

            // `ordinal` 让 `ORDER BY ordinal` 复原用户看到的顺序（Q28）。
            db.execute(
                "INSERT OR IGNORE INTO lesson_assets(lesson_id, asset_id, approved, ordinal)
                 VALUES(?1, ?2, ?3, ?4)",
                params![lesson_id, id, approved.contains(id) as i64, ordinal as i64],
            )
            .map_err(err)?;
        }
    }

    report.objects_created = objects.len();
    report.assets_created = assets_planned.len();
    if !dry_run {
        checkpoint(db, Phase::Assets, &report.assets_created.to_string())?;
    }
    Ok(())
}

// ---------------------------------------------------------------- Phase 6

/// 把旧目录下的文件搬成内容寻址对象。
///
/// 搬运规则：**复制 → 校验 hash → 删源**。任何时刻中断，源文件都完好；
/// 目标已存在且大小一致时只删源，不重复写。
fn phase_objects(
    db: &Connection,
    root: &Path,
    _library_id: &str,
    dry_run: bool,
    report: &mut MigrationReport,
) -> Result<()> {
    // (源路径, 目标路径, 期望 sha256)
    let mut moves: Vec<(PathBuf, PathBuf, String)> = Vec::new();
    let mut seen: BTreeMap<String, PathBuf> = BTreeMap::new();

    for row in asset_rows(db, if dry_run { "data" } else { "legacy_json" })? {
        let (sha, kind, old_path) = row;
        let dest = object_path(root, &sha, &extension_for(&old_path, &kind));
        // 同一内容被多节课引用时，只搬一次。
        if let Some(previous) = seen.get(&sha) {
            if old_path.exists() && !dry_run {
                // 第二份是多余的副本：目标已经有内容了，删掉它释放空间。
                fs::remove_file(&old_path).map_err(err)?;
            }
            let _ = previous;
            continue;
        }
        seen.insert(sha.clone(), dest.clone());
        if old_path.exists() {
            moves.push((old_path, dest, sha));
        } else {
            report
                .warnings
                .push(format!("资料文件不存在：{}", old_path.display()));
        }
    }

    if dry_run {
        report.files_moved = moves.len();
        report.bytes_moved = moves
            .iter()
            .filter_map(|(src, _, _)| fs::metadata(src).ok().map(|m| m.len()))
            .sum();
        return Ok(());
    }

    for (source, dest, expected) in moves {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(err)?;
        }
        let size = fs::metadata(&source).map_err(err)?.len();

        let needs_write = match fs::metadata(&dest) {
            Ok(meta) => meta.len() != size,
            Err(_) => true,
        };

        if needs_write {
            let staging = dest.with_extension(format!(
                "{}.partial",
                dest.extension().and_then(|e| e.to_str()).unwrap_or("obj")
            ));
            fs::copy(&source, &staging).map_err(err)?;
            let (_, actual) = fingerprint(&staging)?;
            if actual != expected {
                let _ = fs::remove_file(&staging);
                report
                    .warnings
                    .push(format!("复制后校验失败，已保留源文件：{}", source.display()));
                continue;
            }
            fs::rename(&staging, &dest).map_err(err)?;
        }

        fs::remove_file(&source).map_err(err)?;
        report.files_moved += 1;
        report.bytes_moved += size;
    }

    checkpoint(db, Phase::Objects, &report.files_moved.to_string())?;

    // 旧目录里可能还剩文件。它们**不是**孤儿——最常见的情况是已删除但可恢复的
    // 课堂（`removed_lessons`）仍在引用它们。不自动删：那样会让「撤销删除」失效。
    //
    // 这句话只是提示，不是警告：本机实测 2 个文件，都属于已删除的课堂。
    let leftover_count = count_files(&root.join("assets"));
    if leftover_count > 0 {
        let still_claimed = count_claimed_legacy_files(db, &root).unwrap_or(0);
        report.warnings.push(format!(
            "assets/ 下还有 {leftover_count} 个文件（其中 {still_claimed} 个属于已删除但可恢复的课堂）。\
             没有迁移也没有删除——它们仍可被「撤销删除」使用。"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------- Phase 7

/// 每节课的完整 JSON。`column` 的取法与 `asset_rows` 相同：
/// 正常迁移读 `legacy_json`；dry run 时它还没被 Phase 4 填充，要读原始的 `data`。
fn results_by_lesson(db: &Connection, column: &str) -> Result<Vec<(String, Value)>> {
    debug_assert!(column == "data" || column == "legacy_json");
    let mut stmt = db
        .prepare(&format!(
            "SELECT id, {column} FROM lessons WHERE {column} IS NOT NULL ORDER BY id"
        ))
        .map_err(err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, raw)| serde_json::from_str::<Value>(&raw).ok().map(|v| (id, v)))
        .collect())
}

/// `{"<asset>/<stage>": ...}` → `{asset: {stage: ...}}`
fn group_by_asset(results: &Value) -> BTreeMap<String, BTreeMap<String, Value>> {
    let mut grouped: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    if let Some(map) = results.as_object() {
        for (key, value) in map {
            if let Some((asset, stage)) = key.split_once('/') {
                grouped
                    .entry(asset.to_owned())
                    .or_default()
                    .insert(stage.to_owned(), value.clone());
            }
        }
    }
    grouped
}

/// 笔记：每个 (课堂, 资料) 一次生成 = 一个 `note_revisions`，条目进 `notes`。
fn phase_notes(db: &Connection, dry_run: bool, report: &mut MigrationReport) -> Result<()> {
    let column = if dry_run { "data" } else { "legacy_json" };
    for (lesson_id, parsed) in results_by_lesson(db, column)? {
        for (asset_id, stages) in group_by_asset(&parsed["results"]) {
            let Some(list) = stages.get("notes").and_then(|v| v.as_array()) else {
                continue;
            };
            if list.is_empty() {
                continue;
            }
            report.notes_migrated += list.len();
            if dry_run {
                continue;
            }

            // 可重入：这一对已经有 revision 就跳过。
            let existing: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM note_revisions WHERE lesson_id=?1 AND asset_id=?2)",
                    params![lesson_id, asset_id],
                    |row| row.get(0),
                )
                .map_err(err)?;
            if existing {
                continue;
            }

            db.execute(
                "INSERT INTO note_revisions(lesson_id, asset_id, origin) VALUES(?1, ?2, 'ai')",
                params![lesson_id, asset_id],
            )
            .map_err(err)?;
            let revision = db.last_insert_rowid();

            for (ordinal, item) in list.iter().enumerate() {
                db.execute(
                    "INSERT INTO notes(revision_id, ordinal, kind, source_ref, text)
                     VALUES(?1, ?2, ?3, ?4, ?5)",
                    params![
                        revision,
                        ordinal as i64,
                        item["kind"].as_str().unwrap_or("knowledge"),
                        item.get("source").filter(|s| !s.is_null()).map(|s| s.to_string()),
                        item["text"].as_str().unwrap_or("")
                    ],
                )
                .map_err(err)?;
            }
        }
    }
    if !dry_run {
        checkpoint(db, Phase::Notes, &report.notes_migrated.to_string())?;
    }
    Ok(())
}

/// 转录：`asr` → `transcript_segments`，`cleanup` 按**索引**回填 `clean_text`，
/// `speakers` → `speaker_segments`。
///
/// `cleanup` 是无 id 的纯字符串数组，只靠位置与 `asr` 对应。长度不等时报警告
/// 而不是静默截断——那会让后续的文本与时间戳错位。
fn phase_transcript(db: &Connection, dry_run: bool, report: &mut MigrationReport) -> Result<()> {
    let column = if dry_run { "data" } else { "legacy_json" };
    for (lesson_id, parsed) in results_by_lesson(db, column)? {
        for (asset_id, stages) in group_by_asset(&parsed["results"]) {
            let Some(asr) = stages.get("asr").and_then(|v| v.as_array()) else {
                continue;
            };
            let cleanup = stages
                .get("cleanup")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if !cleanup.is_empty() && cleanup.len() != asr.len() {
                report.warnings.push(format!(
                    "课堂 {lesson_id} 的资料 {asset_id}：cleanup {} 条与 asr {} 段长度不一致，未回填 clean_text",
                    cleanup.len(),
                    asr.len()
                ));
            }
            let aligned = cleanup.len() == asr.len();

            report.transcript_segments += asr.len();
            if let Some(speakers) = stages.get("speakers").and_then(|v| v.as_array()) {
                report.speaker_segments += speakers.len();
            }
            if dry_run {
                continue;
            }

            let existing: Option<i64> = db
                .query_row(
                    "SELECT id FROM transcript_revisions WHERE lesson_id=?1 AND asset_id=?2 LIMIT 1",
                    params![lesson_id, asset_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(err)?;
            let revision = match existing {
                Some(id) => id,
                None => {
                    db.execute(
                        "INSERT INTO transcript_revisions(lesson_id, asset_id) VALUES(?1, ?2)",
                        params![lesson_id, asset_id],
                    )
                    .map_err(err)?;
                    db.last_insert_rowid()
                }
            };

            let already: i64 = db
                .query_row(
                    "SELECT count(*) FROM transcript_segments WHERE revision_id=?1",
                    [revision],
                    |row| row.get(0),
                )
                .map_err(err)?;
            if already == 0 {
                for (ordinal, segment) in asr.iter().enumerate() {
                    let start = segment["start"].as_f64().unwrap_or(0.0);
                    let end = segment["end"].as_f64().unwrap_or(start);
                    let clean = if aligned {
                        cleanup[ordinal].as_str()
                    } else {
                        None
                    };
                    db.execute(
                        "INSERT INTO transcript_segments
                             (revision_id, ordinal, start_ms, end_ms, text, clean_text, words_json)
                         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            revision,
                            ordinal as i64,
                            (start * 1000.0).round() as i64,
                            (end * 1000.0).round() as i64,
                            segment["text"].as_str().unwrap_or(""),
                            clean,
                            segment
                                .get("words")
                                .filter(|w| !w.is_null())
                                .map(|w| w.to_string())
                        ],
                    )
                    .map_err(err)?;
                }
            }

            let speakers_already: i64 = db
                .query_row(
                    "SELECT count(*) FROM speaker_segments WHERE revision_id=?1",
                    [revision],
                    |row| row.get(0),
                )
                .map_err(err)?;
            if speakers_already == 0 {
                if let Some(speakers) = stages.get("speakers").and_then(|v| v.as_array()) {
                    for (ordinal, segment) in speakers.iter().enumerate() {
                        let start = segment["start"].as_f64().unwrap_or(0.0);
                        let end = segment["end"].as_f64().unwrap_or(start);
                        db.execute(
                            "INSERT INTO speaker_segments
                                 (revision_id, ordinal, start_ms, end_ms, speaker)
                             VALUES(?1, ?2, ?3, ?4, ?5)",
                            params![
                                revision,
                                ordinal as i64,
                                (start * 1000.0).round() as i64,
                                (end * 1000.0).round() as i64,
                                segment["speaker"].as_str().unwrap_or("SPEAKER_00")
                            ],
                        )
                        .map_err(err)?;
                    }
                }
            }
        }
    }
    if !dry_run {
        checkpoint(
            db,
            Phase::Transcript,
            &format!(
                "{} segments / {} speakers",
                report.transcript_segments, report.speaker_segments
            ),
        )?;
    }
    Ok(())
}

/// 课堂总览。`summary_version` 是笔记结构版本，与 `user_version` 无关。
fn phase_summary(db: &Connection, dry_run: bool, report: &mut MigrationReport) -> Result<()> {
    let column = if dry_run { "data" } else { "legacy_json" };
    for (lesson_id, parsed) in results_by_lesson(db, column)? {
        let Some(items) = parsed["summary"].as_array() else {
            continue;
        };
        report.summaries += items.len();
        if dry_run || items.is_empty() {
            continue;
        }

        let already: i64 = db
            .query_row(
                "SELECT count(*) FROM lesson_summaries WHERE lesson_id=?1",
                [&lesson_id],
                |row| row.get(0),
            )
            .map_err(err)?;
        if already > 0 {
            continue;
        }

        let revision = parsed["summary_version"].as_u64().unwrap_or(0) as i64;
        for (ordinal, item) in items.iter().enumerate() {
            db.execute(
                "INSERT INTO lesson_summaries
                     (lesson_id, revision, ordinal, kind, topic, text, schema_version, sources_json)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    lesson_id,
                    revision,
                    ordinal as i64,
                    item["kind"].as_str().unwrap_or("overview"),
                    item["topic"].as_str(),
                    item["text"].as_str().unwrap_or(""),
                    item["schema_version"].as_u64().unwrap_or(2) as i64,
                    item.get("sources").map(|s| s.to_string())
                ],
            )
            .map_err(err)?;
        }
    }
    if !dry_run {
        checkpoint(db, Phase::Summary, &report.summaries.to_string())?;
    }
    Ok(())
}

/// 每个 stage 的运行元数据。v4 的键是 `<asset>/<stage>`，值是模型、耗时、输入 hash。
fn phase_runs(db: &Connection, dry_run: bool, report: &mut MigrationReport) -> Result<()> {
    let column = if dry_run { "data" } else { "legacy_json" };
    for (lesson_id, parsed) in results_by_lesson(db, column)? {
        let Some(runs) = parsed["runs"].as_object() else {
            continue;
        };
        report.stage_runs += runs.len();
        if dry_run {
            continue;
        }

        for (key, run) in runs {
            let (asset_id, stage): (Option<&str>, &str) = match key.split_once('/') {
                Some((asset, stage)) => (Some(asset), stage),
                None => (None, key.as_str()),
            };
            let attempt_id = format!("migrated-{lesson_id}-{}-{stage}", asset_id.unwrap_or("none"));
            let exists: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM stage_attempts WHERE id=?1)",
                    [&attempt_id],
                    |row| row.get(0),
                )
                .map_err(err)?;
            if exists {
                continue;
            }
            // `llm` 在数据里既可能是对象也可能是字符串（不同 worker 版本写法不同），
            // 所以整体存 JSON，而不是拆成 provider / model 两列后再猜。
            let llm_json = run
                .get("llm")
                .filter(|v| !v.is_null())
                .map(|v| v.to_string());
            db.execute(
                "INSERT INTO stage_attempts
                     (id, lesson_id, asset_id, stage, state, provider, model_id,
                      duration_ms, source_sha, started_at,
                      asr, worker_version, llm_json)
                 VALUES(?1, ?2, ?3, ?4, 'succeeded', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    attempt_id,
                    lesson_id,
                    asset_id,
                    stage,
                    run["llm"]["provider"].as_str(),
                    run["llm"]["model"].as_str(),
                    run["duration_ms"].as_i64(),
                    run["source_sha256"].as_str(),
                    run["started_at"].as_str(),
                    run["asr"].as_str(),
                    run["worker_version"].as_str(),
                    llm_json,
                ],
            )
            .map_err(err)?;
        }
    }
    if !dry_run {
        checkpoint(db, Phase::Runs, &report.stage_runs.to_string())?;
    }
    Ok(())
}

/// 统计 `assets/` 下仍被 `removed_lessons` 引用的文件数。
///
/// 用来把「孤儿」和「可恢复课堂的资料」区分开——后者不该被 GC 碰。
fn count_claimed_legacy_files(db: &Connection, _root: &Path) -> Result<usize> {
    let mut stmt = db
        .prepare(
            "SELECT count(*) FROM removed_lessons,
                 json_each(removed_lessons.data, '$.assets') AS a",
        )
        .map_err(err)?;
    let count: i64 = stmt.query_row([], |row| row.get(0)).map_err(err)?;
    Ok(count as usize)
}

/// 递归统计普通文件数量。目录不存在返回 0。
fn count_files(dir: &Path) -> usize {
    match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .map(|entry| {
                let path = entry.path();
                if path.is_dir() {
                    count_files(&path)
                } else if path.is_file() {
                    1
                } else {
                    0
                }
            })
            .sum(),
        Err(_) => 0,
    }
}

/// `verify` 与 `vision` 没有独立的行结构，整块塞进 `stage_results.result_json`。
///
/// v5 就建好了这张表，但一直是空的——它等的就是这两类 stage。
fn phase_whole_results(
    db: &Connection,
    dry_run: bool,
    report: &mut MigrationReport,
) -> Result<()> {
    let column = if dry_run { "data" } else { "legacy_json" };
    for (lesson_id, parsed) in results_by_lesson(db, column)? {
        for (asset_id, stages) in group_by_asset(&parsed["results"]) {
            for stage in super::schema_v6::WHOLE_RESULT_STAGES {
                let Some(value) = stages.get(*stage) else {
                    continue;
                };
                if value.is_null() {
                    continue;
                }
                report.whole_results += 1;
                if dry_run {
                    continue;
                }

                let exists: bool = db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM stage_results
                         WHERE lesson_id=?1 AND asset_id=?2 AND stage=?3)",
                        params![lesson_id, asset_id, stage],
                        |row| row.get(0),
                    )
                    .map_err(err)?;
                if exists {
                    continue;
                }
                db.execute(
                    "INSERT INTO stage_results(lesson_id, asset_id, stage, result_json)
                     VALUES(?1, ?2, ?3, ?4)",
                    params![lesson_id, asset_id, stage, value.to_string()],
                )
                .map_err(err)?;
            }
        }
    }
    if !dry_run {
        checkpoint(db, Phase::WholeResults, &report.whole_results.to_string())?;
    }
    Ok(())
}

// ---------------------------------------------------------------- 增量同步

/// 把一节课的 JSON 同步进关系表。`save()` 每写一次就调它一次。
///
/// # 为什么是「先删后插」
///
/// 做逐字段 diff 要判断每条 note / segment 是新增、修改还是删除，逻辑量与出错面
/// 都远大于收益。整课重写是 O(该课数据量)，而一节课最大 1190 条 speaker 段——
/// 实测几十毫秒，可以接受。
///
/// # 不能删的东西
///
/// `objects` 与 `assets` 是**跨课共享**的（内容寻址），绝不能按 lesson 删。
/// 这里只删 `lesson_assets` 这个关联，object 与本课独占的 asset 行留在原处，
/// 由 GC 判断是否还有人引用。
///
/// # 与全量迁移的关系
///
/// `sync_lesson` 只写派生表，不改 `lessons` 的 `library_id` / `course_id`——那两个
/// 由迁移决定，`save` 不重新推断。`legacy_json` 也不写，`save` 自己负责。
pub fn sync_lesson(db: &Connection, lesson: &Value) -> Result<bool> {
    let id = lesson["id"].as_str().ok_or("课堂缺少 id")?;

    // 还没被迁移的课（没有 library_id）写不进关系表：`assets.library_id` 是
    // NOT NULL，而新导入的课在迁移跑过之前不属于任何 library。
    //
    // 这不是错误，是 Expand 阶段的正常状态——此时 `lessons.data` 就是唯一事实，
    // 由 v4 的读取路径负责。静默跳过，不报错，否则新导入会直接失败。
    // 先确认列存在：`save` 必须能在任何库上工作，包括只建了 `lessons(id, data)`
    // 的老库和测试里的极简库。查一个不存在的列会直接报错，那不该是保存的失败理由。
    let has_library_column: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('lessons') WHERE name = 'library_id')",
            [],
            |row| row.get(0),
        )
        .map_err(err)?;
    if !has_library_column {
        return Ok(false);
    }

    let library_id: Option<String> = db
        .query_row("SELECT library_id FROM lessons WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()
        .map_err(err)?
        .flatten();
    if library_id.is_none() {
        return Ok(false);
    }

    // 1. 清掉本课的派生行。notes 与分段靠 ON DELETE CASCADE 一起走。
    db.execute("DELETE FROM lesson_assets WHERE lesson_id = ?1", [id])
        .map_err(err)?;
    db.execute("DELETE FROM note_revisions WHERE lesson_id = ?1", [id])
        .map_err(err)?;
    db.execute("DELETE FROM transcript_revisions WHERE lesson_id = ?1", [id])
        .map_err(err)?;
    db.execute("DELETE FROM lesson_summaries WHERE lesson_id = ?1", [id])
        .map_err(err)?;
    db.execute("DELETE FROM stage_results WHERE lesson_id = ?1", [id])
        .map_err(err)?;
    db.execute("DELETE FROM stage_attempts WHERE lesson_id = ?1", [id])
        .map_err(err)?;

    // 2. 标量列。
    let object_json = |key: &str| -> Option<String> {
        lesson.get(key).filter(|v| !v.is_null()).map(|v| v.to_string())
    };
    // `courses_v5` 由数据迁移（Phase 4a）建；新导入的库还没跑过迁移时它不存在。
    // 那时 course 只存在于 `lessons.data` 里，`course_id` 留空即可——迁移阶段会补。
    // 课程表可能在三个阶段之一：迁移前只有 `courses(name)`；迁移中途有
    // `courses_v5(id,...)`；迁移完成后 `courses` 已有 id 列。三种都试。
    let course_table = ["courses_v5", "courses"]
        .into_iter()
        .find(|name| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = 'id')",
                [name],
                |row| row.get::<_, bool>(0),
            )
            .unwrap_or(false)
        });
    let course_name = lesson["course"].as_str();
    let course_id: Option<String> = match (course_table, course_name) {
        (Some(table), Some(name)) if !name.is_empty() => db
            .query_row(
                &format!("SELECT id FROM {table} WHERE name = ?1"),
                [name],
                |row| row.get(0),
            )
            .optional()
            .map_err(err)?,
        _ => None,
    };

    db.execute(
        "UPDATE lessons SET
             course_id = ?2,
             title = ?3,
             lesson_date = ?4,
             status = ?5,
             active_step = ?6,
             summary_version = ?7,
             summary_dirty = ?8,
             archived_at = ?9,
             llm_route_json = ?10,
             summary_created_at = ?11,
             summary_sources_json = ?12,
             edits_json = ?13,
             history_json = ?14,
             updated_at = datetime('now')
         WHERE id = ?1",
        params![
            id,
            course_id,
            lesson["title"].as_str().unwrap_or("未命名课堂"),
            lesson["date"].as_str(),
            lesson["status"].as_str().unwrap_or("完成"),
            lesson["active_step"].as_str(),
            lesson["summary_version"].as_u64().unwrap_or(0) as i64,
            lesson["summary_dirty"].as_bool().unwrap_or(false) as i64,
            lesson["archived_at"].as_str(),
            object_json("llm_route"),
            lesson["summary_created_at"].as_str(),
            object_json("summary_sources"),
            object_json("edits"),
            object_json("history"),
        ],
    )
    .map_err(err)?;

    // 3. 资料。object 行是共享的，用 INSERT OR IGNORE 保证存在即可。
    let assets = lesson["assets"].as_array().cloned().unwrap_or_default();
    let approved: BTreeSet<String> = lesson["approved_assets"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    for (ordinal, asset) in assets.iter().enumerate() {
        let Some(asset_id) = asset["id"].as_str() else {
            continue;
        };
        let sha = asset["sha256"].as_str().unwrap_or("");
        if sha.len() != 64 {
            continue;
        }
        db.execute(
            "INSERT OR IGNORE INTO objects(sha256, byte_size, media_kind) VALUES(?1, ?2, ?3)",
            params![
                sha,
                asset["size"].as_u64().unwrap_or(0) as i64,
                asset["kind"].as_str().unwrap_or("other")
            ],
        )
        .map_err(err)?;
        db.execute(
            "INSERT INTO assets(id, library_id, display_name, media_kind, current_sha)
             VALUES(?1, (SELECT library_id FROM lessons WHERE id = ?4), ?2, ?3, ?5)
             ON CONFLICT(id) DO UPDATE SET display_name = excluded.display_name,
                                           current_sha = excluded.current_sha",
            params![
                asset_id,
                asset["name"].as_str().unwrap_or("未命名资料"),
                asset["kind"].as_str().unwrap_or("other"),
                id,
                sha
            ],
        )
        .map_err(err)?;
        db.execute(
            "INSERT INTO asset_versions(asset_id, object_sha, reason)
             VALUES(?1, ?2, 'sync')",
            params![asset_id, sha],
        )
        .map_err(err)?;
        db.execute(
            "INSERT INTO lesson_assets(lesson_id, asset_id, approved, ordinal)
             VALUES(?1, ?2, ?3, ?4)",
            params![id, asset_id, approved.contains(asset_id) as i64, ordinal as i64],
        )
        .map_err(err)?;
    }

    // 4. results 下的各类数据。
    for (asset_id, stages) in group_by_asset(&lesson["results"]) {
        write_notes(db, id, &asset_id, stages.get("notes"))?;
        write_transcript(
            db,
            id,
            &asset_id,
            stages.get("asr"),
            stages.get("cleanup"),
            stages.get("speakers"),
        )?;
        write_whole_results(db, id, &asset_id, &stages)?;
    }

    // 5. 总览。
    if let Some(items) = lesson["summary"].as_array() {
        let revision = lesson["summary_version"].as_u64().unwrap_or(0) as i64;
        for (ordinal, item) in items.iter().enumerate() {
            db.execute(
                "INSERT INTO lesson_summaries
                     (lesson_id, revision, ordinal, kind, topic, text, schema_version, sources_json)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    id,
                    revision,
                    ordinal as i64,
                    item["kind"].as_str().unwrap_or("overview"),
                    item["topic"].as_str(),
                    item["text"].as_str().unwrap_or(""),
                    item["schema_version"].as_u64().unwrap_or(2) as i64,
                    item.get("sources").filter(|s| !s.is_null()).map(|s| s.to_string())
                ],
            )
            .map_err(err)?;
        }
    }

    // 6. 运行记录。
    if let Some(runs) = lesson["runs"].as_object() {
        for (key, run) in runs {
            let (asset_id, stage): (Option<&str>, &str) = match key.split_once('/') {
                Some((asset, stage)) => (Some(asset), stage),
                None => (None, key.as_str()),
            };
            db.execute(
                "INSERT INTO stage_attempts
                     (id, lesson_id, asset_id, stage, state, provider, model_id,
                      duration_ms, source_sha, asr, worker_version, llm_json)
                 VALUES(?1, ?2, ?3, ?4, 'succeeded', ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    format!("sync-{id}-{}-{stage}", asset_id.unwrap_or("none")),
                    id,
                    asset_id,
                    stage,
                    run["llm"]["provider"].as_str(),
                    run["llm"]["model"].as_str(),
                    run["duration_ms"].as_i64(),
                    run["source_sha256"].as_str(),
                    run["asr"].as_str(),
                    run["worker_version"].as_str(),
                    run.get("llm").filter(|v| !v.is_null()).map(|v| v.to_string()),
                ],
            )
            .map_err(err)?;
        }
    }

    Ok(true)
}

fn write_notes(db: &Connection, lesson_id: &str, asset_id: &str, value: Option<&Value>) -> Result<()> {
    let Some(list) = value.and_then(|v| v.as_array()) else {
        return Ok(());
    };
    if list.is_empty() {
        return Ok(());
    }
    db.execute(
        "INSERT INTO note_revisions(lesson_id, asset_id, origin) VALUES(?1, ?2, 'ai')",
        params![lesson_id, asset_id],
    )
    .map_err(err)?;
    let revision = db.last_insert_rowid();
    for (ordinal, item) in list.iter().enumerate() {
        db.execute(
            "INSERT INTO notes(revision_id, ordinal, kind, source_ref, text)
             VALUES(?1, ?2, ?3, ?4, ?5)",
            params![
                revision,
                ordinal as i64,
                item["kind"].as_str().unwrap_or("knowledge"),
                item.get("source").filter(|s| !s.is_null()).map(|s| s.to_string()),
                item["text"].as_str().unwrap_or("")
            ],
        )
        .map_err(err)?;
    }
    Ok(())
}

fn write_transcript(
    db: &Connection,
    lesson_id: &str,
    asset_id: &str,
    asr: Option<&Value>,
    cleanup: Option<&Value>,
    speakers: Option<&Value>,
) -> Result<()> {
    let segments = asr.and_then(|v| v.as_array());
    let clean = cleanup.and_then(|v| v.as_array());
    let aligned = match (segments, clean) {
        (Some(a), Some(c)) => a.len() == c.len(),
        (Some(_), None) => false,
        _ => false,
    };

    if segments.is_some() {
        db.execute(
            "INSERT INTO transcript_revisions(lesson_id, asset_id) VALUES(?1, ?2)",
            params![lesson_id, asset_id],
        )
        .map_err(err)?;
        let revision = db.last_insert_rowid();
        if let Some(list) = segments {
            for (ordinal, segment) in list.iter().enumerate() {
                let start = segment["start"].as_f64().unwrap_or(0.0);
                let end = segment["end"].as_f64().unwrap_or(start);
                db.execute(
                    "INSERT INTO transcript_segments
                         (revision_id, ordinal, start_ms, end_ms, text, clean_text, words_json)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        revision,
                        ordinal as i64,
                        (start * 1000.0).round() as i64,
                        (end * 1000.0).round() as i64,
                        segment["text"].as_str().unwrap_or(""),
                        if aligned {
                            clean.and_then(|c| c[ordinal].as_str())
                        } else {
                            None
                        },
                        segment.get("words").filter(|w| !w.is_null()).map(|w| w.to_string()),
                    ],
                )
                .map_err(err)?;
            }
        }

        if let Some(list) = speakers.and_then(|v| v.as_array()) {
            for (ordinal, segment) in list.iter().enumerate() {
                let start = segment["start"].as_f64().unwrap_or(0.0);
                let end = segment["end"].as_f64().unwrap_or(start);
                db.execute(
                    "INSERT INTO speaker_segments
                         (revision_id, ordinal, start_ms, end_ms, speaker)
                     VALUES(?1, ?2, ?3, ?4, ?5)",
                    params![
                        revision,
                        ordinal as i64,
                        (start * 1000.0).round() as i64,
                        (end * 1000.0).round() as i64,
                        segment["speaker"].as_str().unwrap_or("SPEAKER_00")
                    ],
                )
                .map_err(err)?;
            }
        }
    }
    Ok(())
}

fn write_whole_results(
    db: &Connection,
    lesson_id: &str,
    asset_id: &str,
    stages: &BTreeMap<String, Value>,
) -> Result<()> {
    for stage in super::schema_v6::WHOLE_RESULT_STAGES {
        let Some(value) = stages.get(*stage) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        db.execute(
            "INSERT INTO stage_results(lesson_id, asset_id, stage, result_json)
             VALUES(?1, ?2, ?3, ?4)",
            params![lesson_id, asset_id, stage, value.to_string()],
        )
        .map_err(err)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- 工具

/// `objects/sha256/<前2位>/<hash>.<扩展名>`。
///
/// 两级目录把单目录文件数压到 1/256；扩展名只为用户直接打开时不困惑，
/// 唯一标识永远是 hash 部分。
fn object_path(root: &Path, sha: &str, extension: &str) -> PathBuf {
    let prefix = &sha[..2.min(sha.len())];
    root.join("objects")
        .join("sha256")
        .join(prefix)
        .join(format!("{sha}.{extension}"))
}

/// 旧路径里的扩展名；没有就按 kind 猜一个。
fn extension_for(path: &Path, kind: &str) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_else(|| match kind {
            "audio" => "mp3".into(),
            "images" => "jpg".into(),
            "slides" => "pdf".into(),
            _ => "bin".into(),
        })
}

/// 从课堂 JSON 里取出所有 asset 的 (sha256, kind, path)。
///
/// `column` 用于区分两种状态：正常迁移读 `legacy_json`；dry run 时它还没被填充
/// （填充发生在 Phase 4，而 dry run 不写），所以要读原始的 `data`。
fn asset_rows(db: &Connection, column: &str) -> Result<Vec<(String, String, PathBuf)>> {
    debug_assert!(column == "data" || column == "legacy_json");
    let mut stmt = db
        .prepare(&format!(
            "SELECT json_extract(a.value,'$.sha256'),
                    json_extract(a.value,'$.kind'),
                    json_extract(a.value,'$.path')
             FROM lessons, json_each(lessons.{column}, '$.assets') AS a
             WHERE lessons.{column} IS NOT NULL"
        ))
        .map_err(err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1).unwrap_or_else(|_| "other".into()),
                PathBuf::from(row.get::<_, String>(2)?),
            ))
        })
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    Ok(rows)
}

fn columns_of(db: &Connection, table: &str) -> Result<Vec<String>> {
    let mut stmt = db
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(err)?;
    let names = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    Ok(names)
}

fn fingerprint(path: &Path) -> Result<(u64, String)> {
    let mut file = File::open(path).map_err(err)?;
    let mut hash = Sha256::new();
    let size = io::copy(&mut file, &mut hash).map_err(err)?;
    Ok((size, format!("{:x}", hash.finalize())))
}

/// 每个 Phase 完成写一行，重启后据此跳过已完成的步骤。
fn checkpoint(db: &Connection, phase: Phase, detail: &str) -> Result<()> {
    db.execute(
        "INSERT INTO storage_operations(id, kind, target, state, detail)
         VALUES(?1, 'migrate', ?2, 'committed', ?3)",
        params![Uuid::new_v4().to_string(), phase.id(), detail],
    )
    .map_err(err)?;
    Ok(())
}

/// 已经完成到哪一步。返回最后一次成功的 Phase id。
pub fn last_completed_phase(db: &Connection) -> Result<Option<String>> {
    db.query_row(
        "SELECT target FROM storage_operations
         WHERE kind = 'migrate' AND state = 'committed'
         ORDER BY created_at DESC, rowid DESC LIMIT 1",
        [],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(err)
}

#[cfg(test)]
/// 把 fixture 复制到独立临时目录。
///
/// 多个 `#[ignore]` 测试会共用 `CLASSROOM_MIGRATE_FIXTURE` 指向的同一个库；
/// 先跑的那个会把它迁移完，后跑的就会看到"已经迁过了"而断言失败。
/// 每个测试用自己的一份，`cargo test -- --ignored` 才能一次跑完。
pub(crate) fn isolated_fixture() -> PathBuf {
    // 审计脚本需要对 fixture 本身跑一次迁移再逐项核对，这时不能复制。
    // 设 CLASSROOM_MIGRATE_IN_PLACE=1 即可原地迁移。
    if std::env::var_os("CLASSROOM_MIGRATE_IN_PLACE").is_some() {
        return PathBuf::from(
            std::env::var("CLASSROOM_MIGRATE_FIXTURE")
                .expect("CLASSROOM_MIGRATE_FIXTURE 应指向一个准备好的库副本"),
        );
    }

    fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            if is_reparse_point(&entry)? {
                continue;
            }
            let target = to.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                copy_tree(&entry.path(), &target)?;
            } else {
                fs::copy(entry.path(), &target)?;
            }
        }
        Ok(())
    }

    /// 是不是符号链接或 Windows junction。
    ///
    /// `FileType::is_symlink()` 在 Windows 上**不认 junction**——junction 是
    /// 目录重解析点，`is_symlink()` 返回 false。真实库的 `models` 正是一个
    /// junction，指向 14.5 GB 权重；按 is_dir 判断会一头扎进去递归复制。
    fn is_reparse_point(entry: &std::fs::DirEntry) -> std::io::Result<bool> {
        if entry.file_type()?.is_symlink() {
            return Ok(true);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            if entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }
    let source = PathBuf::from(
        std::env::var("CLASSROOM_MIGRATE_FIXTURE")
            .expect("CLASSROOM_MIGRATE_FIXTURE 应指向一个准备好的库副本"),
    );
    let dir = std::env::temp_dir().join(format!("fixture-copy-{}", Uuid::new_v4()));
    copy_tree(&source, &dir).expect("复制 fixture");
    rebase_asset_paths(&source, &dir);
    dir
}

/// 把副本里 `assets[].path` 的绝对路径从源目录改写到副本目录。
///
/// **不做这一步，测试会搬走源 fixture 的文件。** `phase_objects` 照 JSON 里的
/// `path` 去找源文件——副本里的数据库仍指向原目录，于是它移动的是原库，而不是
/// 副本。这个错误安静地运行了两轮：测试本身通过，只是每次抽走 fixture 里的
/// 11 个文件，直到下一次断言「文件应当存在」才暴露。
#[cfg(test)]
fn rebase_asset_paths(from: &Path, to: &Path) {
    use rusqlite::Connection;
    let Ok(db) = Connection::open(to.join("database/classroom.db")) else {
        return;
    };
    let prefix_from = from.to_string_lossy().to_lowercase();
    let prefix_to = to.to_string_lossy().to_string();
    let from_len = from.to_string_lossy().len();

    let rows: Vec<(String, String)> = match db
        .prepare("SELECT id, data FROM lessons WHERE data IS NOT NULL")
        .and_then(|mut stmt| {
            stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        }) {
        Ok(rows) => rows,
        Err(_) => return,
    };

    for (id, raw) in rows {
        let Ok(mut lesson) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let mut touched = false;
        if let Some(assets) = lesson["assets"].as_array_mut() {
            for asset in assets {
                if let Some(path) = asset["path"].as_str() {
                    if path.len() >= from_len && path.to_lowercase().starts_with(&prefix_from) {
                        asset["path"] = Value::String(format!("{prefix_to}{}", &path[from_len..]));
                        touched = true;
                    }
                }
            }
        }
        if touched {
            let _ = db.execute(
                "UPDATE lessons SET data = ?2 WHERE id = ?1",
                rusqlite::params![id, lesson.to_string()],
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("classroom-migrate-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    /// 造一个 v4 形态的库：两列 lessons、单列 courses、旧目录布局。
    fn v4_library(root: &Path) -> Connection {
        let mut db = Connection::open(root.join("classroom.db")).expect("打开库");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("migrate to 5");
        // 回到 v4 的形态：目标表已建好，但旧列还在，数据只填 data。
        db.execute_batch(
            "INSERT INTO courses(name) VALUES('Calculus I'), ('English 11');
             INSERT INTO lessons(id, data) VALUES
               ('L1', '{\"id\":\"L1\",\"course\":\"Calculus I\",\"title\":\"导数\",\"date\":\"2026-11-24\",
                         \"status\":\"完成\",\"assets\":[
                           {\"id\":\"A1\",\"kind\":\"audio\",\"name\":\"a.mp3\",\"size\":16,
                            \"sha256\":\"SHA_A\",\"path\":\"PATH_A\"}],
                         \"approved_assets\":[\"A1\"],\"summary_version\":2}'),
               ('L2', '{\"id\":\"L2\",\"course\":\"English 11\",\"title\":\"写作\",\"date\":\"2026-11-25\",
                         \"status\":\"完成\",\"assets\":[
                           {\"id\":\"A2\",\"kind\":\"audio\",\"name\":\"b.mp3\",\"size\":16,
                            \"sha256\":\"SHA_B\",\"path\":\"PATH_B\"}],
                         \"approved_assets\":[],\"summary_version\":0}');",
        )
        .expect("造 v4 数据");
        db
    }

    /// 造真实文件并把 JSON 里的占位路径替换成实际路径。
    fn plant_files(root: &Path, db: &Connection) -> (PathBuf, PathBuf) {
        let a = root.join("assets/audio/L1/A1.mp3");
        let b = root.join("assets/audio/L2/A2.mp3");
        fs::create_dir_all(a.parent().unwrap()).unwrap();
        fs::create_dir_all(b.parent().unwrap()).unwrap();
        fs::write(&a, vec![1u8; 16]).unwrap();
        fs::write(&b, vec![2u8; 16]).unwrap();

        let sha_a = hex_of(&a);
        let sha_b = hex_of(&b);
        for (id, sha, path, name) in [
            ("L1", &sha_a, &a, "a.mp3"),
            ("L2", &sha_b, &b, "b.mp3"),
        ] {
            let raw: String = db
                .query_row("SELECT data FROM lessons WHERE id=?1", [id], |r| r.get(0))
                .unwrap();
            let mut v: Value = serde_json::from_str(&raw).unwrap();
            v["assets"][0]["sha256"] = Value::String(sha.clone());
            v["assets"][0]["path"] = Value::String(path.to_string_lossy().to_string());
            v["assets"][0]["name"] = Value::String(name.into());
            db.execute(
                "UPDATE lessons SET data=?2 WHERE id=?1",
                params![id, serde_json::to_string(&v).unwrap()],
            )
            .unwrap();
        }
        (a, b)
    }


    fn hex_of(path: &Path) -> String {
        use std::io::Read;
        let mut f = File::open(path).unwrap();
        let mut hash = Sha256::new();
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).unwrap();
        hash.update(&buf);
        format!("{:x}", hash.finalize())
    }

    #[test]
    fn a_dry_run_changes_nothing() {
        let root = scratch();
        let mut db = v4_library(&root);
        plant_files(&root, &db);

        let before: Vec<(String, String)> = db
            .prepare("SELECT id, data FROM lessons ORDER BY id").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
            .collect::<rusqlite::Result<Vec<_>>>().unwrap();

        let report = migrate_library(&mut db, &root, "测试库", true).expect("dry run");
        assert!(report.library_id.len() > 0);
        assert_eq!(report.lessons_expanded, 2);
        assert_eq!(report.files_moved, 2, "dry run 应当报告将移动的文件数");

        // 库没有任何新行
        let libraries: i64 = db
            .query_row("SELECT count(*) FROM libraries", [], |r| r.get(0)).unwrap();
        assert_eq!(libraries, 0, "dry run 不应建 library 行");

        // 文件仍在原处
        assert!(root.join("assets/audio/L1/A1.mp3").is_file());
        assert!(root.join("assets/audio/L2/A2.mp3").is_file());

        let after: Vec<(String, String)> = db
            .prepare("SELECT id, data FROM lessons ORDER BY id").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
            .collect::<rusqlite::Result<Vec<_>>>().unwrap();
        assert_eq!(before, after, "dry run 不得改动任何行");
    }

    #[test]
    fn migrating_expands_lessons_and_moves_files_to_content_addresses() {
        let root = scratch();
        let mut db = v4_library(&root);
        let (a, _b) = plant_files(&root, &db);
        let sha_a = hex_of(&a);

        let report = migrate_library(&mut db, &root, "测试库", false).expect("迁移");

        assert_eq!(report.library_id.len() > 0, true);
        assert_eq!(report.courses_created, 2);
        assert_eq!(report.lessons_expanded, 2);
        assert_eq!(report.objects_created, 2);
        assert_eq!(report.files_moved, 2);

        // 课已经填好新列
        let (title, course, legacy_kept): (String, String, bool) = db
            .query_row(
                "SELECT title, course_id, legacy_json IS NOT NULL FROM lessons WHERE id='L1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(title, "导数");
        assert!(!course.is_empty(), "course_id 应当指向新 courses 表");
        assert!(legacy_kept, "legacy_json 必须保留原始 data");

        // 文件搬到了内容寻址路径，源文件已删
        let moved = object_path(&root, &sha_a, "mp3");
        assert!(moved.is_file(), "对象应当在 {}", moved.display());
        assert_eq!(fs::read(&moved).unwrap(), vec![1u8; 16]);
        assert!(!a.exists(), "源文件搬完后应当删除");

        // 关系表就位
        let objects: i64 = db
            .query_row("SELECT count(*) FROM objects", [], |r| r.get(0)).unwrap();
        assert_eq!(objects, 2);
        let approved: i64 = db
            .query_row(
                "SELECT approved FROM lesson_assets WHERE lesson_id='L1' AND asset_id='A1'",
                [], |r| r.get(0)).unwrap();
        assert_eq!(approved, 1, "approved_assets 里的 id 应当标记为已审批");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn running_the_migration_twice_is_a_no_op() {
        let root = scratch();
        let mut db = v4_library(&root);
        plant_files(&root, &db);

        migrate_library(&mut db, &root, "测试库", false).expect("第一次");
        let first: (i64, i64, i64) = (
            db.query_row("SELECT count(*) FROM libraries", [], |r| r.get(0)).unwrap(),
            db.query_row("SELECT count(*) FROM objects", [], |r| r.get(0)).unwrap(),
            db.query_row("SELECT count(*) FROM assets", [], |r| r.get(0)).unwrap(),
        );

        let report = migrate_library(&mut db, &root, "测试库", false).expect("第二次");
        let second: (i64, i64, i64) = (
            db.query_row("SELECT count(*) FROM libraries", [], |r| r.get(0)).unwrap(),
            db.query_row("SELECT count(*) FROM objects", [], |r| r.get(0)).unwrap(),
            db.query_row("SELECT count(*) FROM assets", [], |r| r.get(0)).unwrap(),
        );

        assert_eq!(first, second, "重复迁移不得新增行");
        assert_eq!(report.files_moved, 0, "文件已经搬过，第二次不应再动");

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn two_lessons_referencing_one_file_produce_one_object() {
        let root = scratch();
        let mut db = v4_library(&root);
        plant_files(&root, &db);

        // 让 L2 引用 L1 的同一个文件（同 sha256、不同 asset id）。
        let shared: String = db
            .query_row(
                "SELECT json_extract(data,'$.assets[0].sha256') FROM lessons WHERE id='L1'",
                [], |r| r.get(0)).unwrap();
        let raw: String = db
            .query_row("SELECT data FROM lessons WHERE id='L2'", [], |r| r.get(0)).unwrap();
        let mut v: Value = serde_json::from_str(&raw).unwrap();
        v["assets"][0]["sha256"] = Value::String(shared.clone());
        db.execute(
            "UPDATE lessons SET data=?2 WHERE id='L2'",
            params!["L2", serde_json::to_string(&v).unwrap()],
        ).unwrap();

        let report = migrate_library(&mut db, &root, "测试库", false).expect("迁移");
        assert_eq!(report.objects_created, 1, "同一内容只应产生一个对象");

        let assets: i64 = db
            .query_row("SELECT count(*) FROM assets", [], |r| r.get(0)).unwrap();
        assert_eq!(assets, 2, "两份资料各行一行，但指向同一对象");

        fs::remove_dir_all(&root).ok();
    }
}

/// 用**真实课堂库的副本**跑完整迁移。
///
/// 默认跳过：依赖外部样本。准备方式见 `legacy-migration-2.1.md` Phase 1——
/// 必须用 SQLite backup API 复制数据库，并且**把 JSON 里的绝对路径改写到副本内**，
/// 否则迁移会移动原库的文件。
#[cfg(test)]
mod real_library {
    use super::*;
    use crate::migrate::isolated_fixture;
    use crate::schema;

    #[test]
    #[ignore = "needs CLASSROOM_MIGRATE_FIXTURE pointing at a prepared library copy"]
    fn a_real_library_migrates_without_losing_a_lesson_or_an_asset() {
    let root = isolated_fixture();
    let mut db = Connection::open(root.join("database/classroom.db")).expect("打开副本");
    schema::configure(&db).expect("configure");
    schema::migrate_library_schema(&mut db, None).expect("升到 schema 5");

    let lessons_before: i64 = db
        .query_row("SELECT count(*) FROM lessons", [], |r| r.get(0))
        .expect("lessons");
    let assets_before: i64 = db
        .query_row(
            "SELECT count(*) FROM lessons, json_each(lessons.data, '$.assets')",
            [],
            |r| r.get(0),
        )
        .expect("assets");

    let dry = migrate_library(&mut db, &root, "副本", true).expect("dry run");
    assert_eq!(dry.lessons_expanded as i64, lessons_before);
    assert_eq!(dry.assets_created as i64, assets_before);
    assert_eq!(
        db.query_row("SELECT count(*) FROM libraries", [], |r| r.get::<_, i64>(0)).unwrap(),
        0,
        "dry run 不得建 library 行"
    );

    let report = migrate_library(&mut db, &root, "副本", false).expect("迁移");

    assert_eq!(report.lessons_expanded as i64, lessons_before, "课堂数量必须一致");
    assert_eq!(report.assets_created as i64, assets_before, "资料数量必须一致");
    assert!(
        report.objects_created <= report.assets_created,
        "对象数不应超过资料数（内容寻址只会更少）"
    );
    // 全新 fixture：每个对象搬一次，源目录清空。
    // 已迁过的 fixture：文件夹已在 objects/ 下，files_moved 为 0——这是重跑的正常结果，
    // 不是失败。两种状态都要成立，所以用 ≤ 而不是 =。
    assert!(
        report.files_moved <= report.objects_created,
        "搬运数 {} 不应超过对象数 {}",
        report.files_moved,
        report.objects_created
    );

    // Phase 7–9：笔记、转录、总览、运行记录都必须真的写进去。
    assert!(report.notes_migrated > 0, "应当迁出笔记");
    assert!(report.transcript_segments > 0, "应当迁出转录段落");
    assert!(report.speaker_segments > 0, "应当迁出说话人段落");
    assert!(report.summaries > 0, "应当迁出课堂总览");
    assert!(report.stage_runs > 0, "应当迁出 stage 运行记录");

    let notes: i64 = db
        .query_row("SELECT count(*) FROM notes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(notes as usize, report.notes_migrated);

    let segments: i64 = db
        .query_row("SELECT count(*) FROM transcript_segments", [], |r| r.get(0))
        .unwrap();
    assert_eq!(segments as usize, report.transcript_segments);

    let speakers: i64 = db
        .query_row("SELECT count(*) FROM speaker_segments", [], |r| r.get(0))
        .unwrap();
    assert_eq!(speakers as usize, report.speaker_segments);

    // cleanup 是纯字符串数组，只能按位置对齐。真实库里 4 节课全部对齐，
    // 所以每一段都应当有 clean_text。若这里下降，说明某节课的长度不一致。
    let filled: i64 = db
        .query_row(
            "SELECT count(*) FROM transcript_segments WHERE clean_text IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        filled, segments,
        "cleanup 应当完整回填；有缺口说明长度对不上，检查 warnings"
    );

    // 时间戳单位是毫秒。若误把秒写进来，最大值会小于音频时长（分钟量级）。
    let max_end: i64 = db
        .query_row("SELECT max(end_ms) FROM transcript_segments", [], |r| r.get(0))
        .unwrap();
    assert!(
        max_end > 60_000,
        "end_ms 看起来不是毫秒（最大值 {max_end}），检查是否漏乘 1000"
    );
    // 真实库的 assets/ 会残留「已删除但可恢复的课堂」的资料——那是预期内的，
    // 迁移不删它们（删了「撤销删除」就失效）。除此之外不应有别的警告。
    let unexpected: Vec<&String> = report
        .warnings
        .iter()
        .filter(|w| !w.contains("属于已删除但可恢复的课堂"))
        .collect();
    assert!(unexpected.is_empty(), "非预期警告：{unexpected:?}");

    // 数据行数不变，legacy_json 保留原文
    let lessons_after: i64 = db
        .query_row("SELECT count(*) FROM lessons", [], |r| r.get(0))
        .unwrap();
    assert_eq!(lessons_after, lessons_before);
    let missing_legacy: i64 = db
        .query_row(
            "SELECT count(*) FROM lessons WHERE legacy_json IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(missing_legacy, 0, "每节课都应保留 legacy_json");

    // 所有资料都指向 objects/ 下真实存在的文件
    let mut stmt = db
        .prepare("SELECT sha256, byte_size FROM objects")
        .unwrap();
    let objects: Vec<(String, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(objects.len() as usize, report.objects_created);
    let mut found = 0;
    for (sha, size) in &objects {
        let dir = root.join("objects/sha256").join(&sha[..2]);
        let exists = fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .any(|e| e.file_name().to_string_lossy().starts_with(&sha[..16]))
            })
            .unwrap_or(false);
        if exists {
            found += 1;
            let _ = size;
        }
    }
    assert_eq!(found, objects.len(), "每个 objects 行都应有对应的磁盘文件");

    // 旧的 assets/ 目录应当已经空了（文件全部搬走）。
    // 必须递归数：`assets/<kind>/<lesson>/<asset>.<ext>` 是三层，
    // 只数第一层会让这条断言永远通过。
    let mut leftovers = 0usize;
    let mut stack = vec![root.join("assets")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push(entry.path()),
                Ok(t) if t.is_file() => leftovers += 1,
                _ => {}
            }
        }
    }
    // `assets/` 里可以留下文件，但只允许是「已删除但可恢复的课堂」的资料。
    // 本机实测就是这种情况：2 个文件属于 removed_lessons 里的两节课。
    let removed_assets: i64 = db
        .query_row(
            "SELECT count(*) FROM removed_lessons, json_each(removed_lessons.data, '$.assets')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        leftovers as i64, removed_assets,
        "旧目录残留 {leftovers} 个，应当正好等于可恢复课堂的资料数 {removed_assets}"
    );

    let integrity: String = db
        .pragma_query_value(None, "integrity_check", |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
}
}

#[cfg(test)]
mod sync_perf {
    use super::*;
    use crate::migrate::isolated_fixture;
    use crate::schema;
    use std::time::Instant;

    /// 保存一节课要多久？用户每次编辑都会走这条路。
    ///
    /// 最坏情况是数据量最大的那节课（193 段转录 + 1190 段说话人 + 137 条笔记）。
    /// 如果超过几百毫秒，就得改成增量同步，而不是整课重写。
    #[test]
    #[ignore = "needs CLASSROOM_MIGRATE_FIXTURE pointing at a prepared library copy"]
    fn syncing_the_largest_lesson_stays_below_a_frame_budget() {
        let root = isolated_fixture();
        let mut db = Connection::open(root.join("database/classroom.db")).expect("打开");
        schema::configure(&db).expect("configure");
        schema::migrate_library_schema(&mut db, None).expect("schema");
        migrate_library(&mut db, &root, "副本", false).expect("迁移");

        // 找出段落最多的那节课。
        let (id, speakers): (String, i64) = db
            .query_row(
                "SELECT tr.lesson_id, count(ss.id)
                 FROM transcript_revisions tr
                 JOIN speaker_segments ss ON ss.revision_id = tr.id
                 GROUP BY tr.lesson_id ORDER BY 2 DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("找到最大课堂");

        let (lesson, _) = crate::assemble::assemble(&db, &id).expect("拼装");
        eprintln!("最大课堂 {id}：{speakers} 段说话人");

        // 跑三次取中位数，避免第一次的冷缓存。
        //
        // 测的是 `save` 而不是 `sync_lesson`：那才是用户每次编辑走的路。直接调
        // `sync_lesson` 会绕过 `save` 的事务，1190 次隐式提交的开销就测不到——
        // 而这个测试存在的理由正是回答"编辑一次要等多久"。
        let mut timings = Vec::new();
        for _ in 0..3 {
            let started = Instant::now();
            crate::save(&db, &lesson).expect("保存");
            timings.push(started.elapsed());
        }
        timings.sort();
        let median = timings[1];
        eprintln!(
            "save（含 sync_lesson）三次: {:?} / {:?} / {:?}，中位数 {:?}",
            timings[0], timings[1], timings[2], median
        );

        // 同步后行数必须回到原样——这是正确性，不只是性能。
        let after: i64 = db
            .query_row(
                "SELECT count(*) FROM speaker_segments ss
                 JOIN transcript_revisions tr ON tr.id = ss.revision_id
                 WHERE tr.lesson_id = ?1",
                [&id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(after, speakers, "同步后段落数必须不变");

        // 100ms 是"点击保存不该有等待感"的上限。包事务之前这条是 500ms——
        // 那时每段说话人各自提交，2490 段就是 2490 次事务，实测 165ms。
        // 现在一次提交，实测 28ms，余量留给更慢的 CI 机器。
        assert!(
            median.as_millis() < 100,
            "整课重写太慢（{:?}），改成增量同步",
            median
        );
    }
}
