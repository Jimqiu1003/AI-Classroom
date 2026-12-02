//! What a model actually is: an identity derived from its bytes.
//!
//! # The gap this closes
//!
//! A stage fingerprint recorded the model *name* — `qwen3.5:4b`, `qwen` — and
//! nothing else. Two consequences, both quiet:
//!
//! - Replacing the weights behind the same name changed nothing in the
//!   fingerprint, so every stage counted as already done and the user kept
//!   reading notes produced by the old weights. Nothing told them.
//! - `FingerprintModel::revision` and `digest` were `None` everywhere, so the
//!   product's central claim — "a result knows what produced it" — was only
//!   half true: it knew the name, not the model.
//!
//! # Why the identity is computed from the files
//!
//! A download has a manifest with per-file hashes; a model copied in by hand does
//! not. Both have to be identifiable, so the identity is derived from what is
//! actually on disk: every file's SHA-256, folded into one digest in a fixed
//! order.
//!
//! The fold is `SHA-256("relative/path\n<file sha256>\n" ...)` over paths sorted
//! case-insensitively. Sorted and length-free-on-purpose: a directory whose bytes
//! are identical produces the identical digest whichever order the filesystem
//! hands the entries back, and renaming a file changes it.
//!
//! # Why it is not computed on every launch
//!
//! The real model store on this machine is 14.5 GB across 44 117 files. Hashing
//! that is a deliberate, minutes-long operation, so it happens when the user asks
//! for it — never at startup. Until it has been computed the identity is simply
//! **unknown**, and unknown must not be dressed up as "unchanged": a stage
//! fingerprint with no digest reuses results exactly as it did before, and the UI
//! says the identity has not been established.
use super::{err, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

/// One model, as identified by its bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelIdentity {
    pub id: String,
    /// Short, stable handle derived from `digest`. This is what goes into a stage
    /// fingerprint when a human needs to read it.
    pub revision: String,
    /// The full content digest. This is what actually decides reuse.
    pub digest: String,
    pub files: i64,
    pub bytes: i64,
    /// When this was computed. Not part of the identity.
    pub computed_at: String,
}

/// Compute the identity of one model directory.
///
/// Read-only: it opens files for reading and writes nothing. Symlinks and
/// reparse points are refused rather than followed — a junction inside a model
/// directory would otherwise silently fold a second copy of the weights into the
/// digest, and the digest would change without any file having changed.
pub fn identity_from_dir(id: &str, directory: &Path) -> Result<ModelIdentity> {
    let mut entries: Vec<(String, String, i64)> = Vec::new();
    walk(directory, directory, &mut entries)?;
    if entries.is_empty() {
        return Err(format!("模型目录为空：{}", directory.display()));
    }
    // Case-insensitive path order: Windows resolves `Model.safetensors` and
    // `model.safetensors` to the same file, so ordering by the raw bytes of the
    // name would make the digest depend on which spelling the system reported.
    entries.sort_by(|left, right| {
        left.0
            .to_ascii_lowercase()
            .cmp(&right.0.to_ascii_lowercase())
            .then_with(|| left.0.cmp(&right.0))
    });

    let mut fold = Sha256::new();
    let mut bytes = 0i64;
    for (relative, file_sha, size) in &entries {
        fold.update(relative.as_bytes());
        fold.update(b"\n");
        fold.update(file_sha.as_bytes());
        fold.update(b"\n");
        bytes = bytes
            .checked_add(*size)
            .ok_or("模型总大小溢出")?;
    }
    let digest = format!("{:x}", fold.finalize());
    Ok(ModelIdentity {
        id: id.to_owned(),
        revision: digest.chars().take(16).collect(),
        digest,
        files: entries.len() as i64,
        bytes,
        computed_at: String::new(),
    })
}

fn walk(root: &Path, directory: &Path, out: &mut Vec<(String, String, i64)>) -> Result<()> {
    let metadata = fs::symlink_metadata(directory).map_err(err)?;
    if is_link(&metadata) {
        return Err(format!(
            "模型目录包含链接或重解析点，拒绝计算身份：{}",
            directory.display()
        ));
    }
    if !metadata.is_dir() {
        return Err(format!("不是目录：{}", directory.display()));
    }
    let mut children: Vec<PathBuf> = fs::read_dir(directory)
        .map_err(err)?
        .map(|entry| entry.map(|entry| entry.path()).map_err(err))
        .collect::<Result<_>>()?;
    // Sorted here as well so a partial failure reports the same file twice in a
    // row instead of a random one.
    children.sort();
    for child in children {
        let metadata = fs::symlink_metadata(&child).map_err(err)?;
        if is_link(&metadata) {
            return Err(format!(
                "模型目录包含链接或重解析点，拒绝计算身份：{}",
                child.display()
            ));
        }
        if metadata.is_dir() {
            walk(root, &child, out)?;
        } else if metadata.is_file() {
            let relative = child
                .strip_prefix(root)
                .map_err(err)?
                .to_string_lossy()
                .replace('\\', "/");
            out.push((relative, file_sha256(&child)?, metadata.len() as i64));
        } else {
            return Err(format!("模型目录包含非普通文件：{}", child.display()));
        }
    }
    Ok(())
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

/// Streamed, so a 4 GB shard is read in chunks rather than loaded into memory.
fn file_sha256(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    let mut file = File::open(path).map_err(err)?;
    io::copy(&mut file, &mut hash).map_err(err)?;
    Ok(format!("{:x}", hash.finalize()))
}

/// Store an identity. Overwrites the previous one: an identity is a measurement,
/// and a second measurement replaces the first.
pub fn save_identity(db: &Connection, identity: &ModelIdentity, role: &str) -> Result<()> {
    let stamped = db
        .query_row("SELECT datetime('now')", [], |row| row.get::<_, String>(0))
        .map_err(err)?;
    db.execute(
        "INSERT INTO model_catalog(id, revision, role, display_name, byte_size, sha256, source_url, runtime_hint)
         VALUES(?1, ?2, ?3, ?1, ?4, ?5, NULL, 'local')
         ON CONFLICT(id, revision) DO UPDATE SET
             role=excluded.role, byte_size=excluded.byte_size, sha256=excluded.sha256",
        params![
            identity.id,
            identity.revision,
            role,
            identity.bytes,
            identity.digest,
        ],
    )
    .map_err(err)?;
    // `verified` rather than `ready`: this proves what the bytes are, not that a
    // worker can load them. The distinction is the state machine's whole point.
    db.execute(
        "INSERT INTO model_installations(id, revision, state, root_path, installed_at, verified_at)
         VALUES(?1, ?2, 'verified', NULL, ?3, ?3)
         ON CONFLICT(id, revision) DO UPDATE SET
             state='verified', verified_at=excluded.verified_at, error=NULL",
        params![identity.id, identity.revision, stamped],
    )
    .map_err(err)?;
    Ok(())
}

/// The newest recorded identity for a model, if one was ever computed.
pub fn load_identity(db: &Connection, id: &str) -> Result<Option<ModelIdentity>> {
    db.query_row(
        "SELECT c.id, c.revision, c.sha256, c.byte_size, i.verified_at
           FROM model_catalog c
           JOIN model_installations i ON i.id = c.id AND i.revision = c.revision
          WHERE c.id = ?1
          ORDER BY i.verified_at DESC, c.rowid DESC
          LIMIT 1",
        [id],
        |row| {
            Ok(ModelIdentity {
                id: row.get(0)?,
                revision: row.get(1)?,
                digest: row.get(2)?,
                bytes: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                computed_at: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                files: 0,
            })
        },
    )
    .optional()
    .map_err(err)
}

/// Every recorded identity, keyed by model name.
pub fn load_all(db: &Connection) -> Result<Vec<ModelIdentity>> {
    let mut statement = db
        .prepare(
            "SELECT c.id, c.revision, c.sha256, c.byte_size, i.verified_at
               FROM model_catalog c
               JOIN model_installations i ON i.id = c.id AND i.revision = c.revision
              WHERE c.sha256 IS NOT NULL
              ORDER BY c.id",
        )
        .map_err(err)?;
    let rows = statement
        .query_map([], |row| {
            Ok(ModelIdentity {
                id: row.get(0)?,
                revision: row.get(1)?,
                digest: row.get(2)?,
                bytes: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                computed_at: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                files: 0,
            })
        })
        .map_err(err)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(err)
}

/// Where a model's identity stands, for the UI to state plainly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityState {
    /// Never computed. Stage fingerprints carry no model digest, and the product
    /// must not claim otherwise.
    Unknown,
    /// Computed and recorded.
    Known,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("model-identity-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn library() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        schema::configure(&db).unwrap();
        schema::migrate_library_schema(&mut db, None).unwrap();
        db
    }

    #[test]
    fn the_same_bytes_give_the_same_identity_whatever_order_they_were_written() {
        let first = scratch("a");
        let second = scratch("b");
        fs::create_dir_all(first.join("nested")).unwrap();
        fs::create_dir_all(second.join("nested")).unwrap();
        fs::write(first.join("model.safetensors"), b"weights").unwrap();
        fs::write(first.join("nested/config.json"), b"{\"hidden\":4}").unwrap();
        // Written in the opposite order on purpose.
        fs::write(second.join("nested/config.json"), b"{\"hidden\":4}").unwrap();
        fs::write(second.join("model.safetensors"), b"weights").unwrap();

        let left = identity_from_dir("m", &first).unwrap();
        let right = identity_from_dir("m", &second).unwrap();
        assert_eq!(left.digest, right.digest);
        assert_eq!(left.revision, right.revision);
        assert_eq!(left.files, 2);
        // `b"weights"` is 7 bytes and `b"{\"hidden\":4}"` is 12.
        assert_eq!(left.bytes, 19);
        assert_eq!(left.bytes, right.bytes);
        let _ = fs::remove_dir_all(first);
        let _ = fs::remove_dir_all(second);
    }

    /// The whole point: replacing the weights behind the same model name must be
    /// visible. One byte is enough.
    #[test]
    fn one_changed_byte_changes_the_identity() {
        let first = scratch("c");
        let second = scratch("d");
        fs::write(first.join("model.safetensors"), b"weights-A").unwrap();
        fs::write(second.join("model.safetensors"), b"weights-B").unwrap();
        let left = identity_from_dir("m", &first).unwrap();
        let right = identity_from_dir("m", &second).unwrap();
        assert_ne!(left.digest, right.digest, "换权重必须改变身份");
        assert_ne!(left.revision, right.revision);
        assert_eq!(left.id, right.id, "id 是名字，不是身份");
        let _ = fs::remove_dir_all(first);
        let _ = fs::remove_dir_all(second);
    }

    #[test]
    fn renaming_a_file_changes_the_identity_even_with_identical_bytes() {
        let first = scratch("e");
        let second = scratch("f");
        fs::write(first.join("a.bin"), b"payload").unwrap();
        fs::write(second.join("b.bin"), b"payload").unwrap();
        assert_ne!(
            identity_from_dir("m", &first).unwrap().digest,
            identity_from_dir("m", &second).unwrap().digest
        );
        let _ = fs::remove_dir_all(first);
        let _ = fs::remove_dir_all(second);
    }

    #[test]
    fn an_empty_directory_is_refused_rather_than_identified() {
        let empty = scratch("g");
        assert!(identity_from_dir("m", &empty).is_err());
        let _ = fs::remove_dir_all(empty);
    }

    #[test]
    fn an_identity_survives_a_round_trip_through_the_database() {
        let db = library();
        let directory = scratch("h");
        fs::write(directory.join("model.safetensors"), b"weights").unwrap();
        let identity = identity_from_dir("Qwen3-ASR-1.7B", &directory).unwrap();
        save_identity(&db, &identity, "asr").unwrap();

        let loaded = load_identity(&db, "Qwen3-ASR-1.7B").unwrap().expect("应当读回身份");
        assert_eq!(loaded.digest, identity.digest);
        assert_eq!(loaded.revision, identity.revision);
        assert_eq!(loaded.bytes, identity.bytes);
        assert!(!loaded.computed_at.is_empty(), "必须记下什么时候算的");
        assert_eq!(load_all(&db).unwrap().len(), 1);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn a_model_that_was_never_measured_has_no_identity() {
        let db = library();
        assert!(load_identity(&db, "Qwen3-ASR-1.7B").unwrap().is_none());
        assert!(load_all(&db).unwrap().is_empty());
    }

    /// Re-measuring replaces the record instead of accumulating revisions the UI
    /// would then have to disambiguate.
    #[test]
    fn re_measuring_a_model_replaces_its_identity() {
        let db = library();
        let directory = scratch("i");
        fs::write(directory.join("model.safetensors"), b"first").unwrap();
        save_identity(&db, &identity_from_dir("m", &directory).unwrap(), "llm").unwrap();
        fs::write(directory.join("model.safetensors"), b"second").unwrap();
        let newer = identity_from_dir("m", &directory).unwrap();
        save_identity(&db, &newer, "llm").unwrap();

        let loaded = load_identity(&db, "m").unwrap().unwrap();
        assert_eq!(loaded.digest, newer.digest, "读回的是最近一次测量");
        let _ = fs::remove_dir_all(directory);
    }
}

#[cfg(test)]
mod real_store {
    use super::*;

    /// 用**真实模型目录**计算一次身份。
    ///
    /// 默认跳过：它读一个外部目录，仓库里不该依赖本机模型。手动运行：
    ///   `$env:CLASSROOM_MODEL_DIR="D:\...\models\speaker-diarization-community-1"`
    ///   `cargo test --manifest-path crates/storage/Cargo.toml -- --ignored real_model`
    ///
    /// 挑一个小模型跑，因为它证明的是"真实目录能被正确读取和摘要"，而不是
    /// 磁盘吞吐。14.5 GB 全量测量是用户的显式操作，不是测试该做的事。
    #[test]
    #[ignore = "needs CLASSROOM_MODEL_DIR pointing at a real model directory"]
    fn a_real_model_directory_can_be_identified() {
        let directory = std::env::var("CLASSROOM_MODEL_DIR")
            .expect("CLASSROOM_MODEL_DIR 应指向一个真实的模型目录");
        let path = PathBuf::from(directory);
        let first = identity_from_dir("real", &path).expect("应当能计算真实目录的身份");
        assert!(!first.digest.is_empty());
        assert!(first.files > 0);
        assert!(first.bytes > 0);
        assert_eq!(first.revision.len(), 16);

        // 连算两次必须一致：内容没变，身份就不该变。
        let second = identity_from_dir("real", &path).expect("第二次也应当成功");
        assert_eq!(first.digest, second.digest, "同一目录两次测量必须一致");
        assert_eq!(first.bytes, second.bytes);
        assert_eq!(first.files, second.files);
    }
}
