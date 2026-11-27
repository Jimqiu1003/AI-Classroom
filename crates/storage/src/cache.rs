use super::{err, library_backup::is_link, source::checked_dir, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const NAMESPACE: &str = "stage-cache-v1";

/// Derive a key from a fully specified run. For model stages the caller must
/// supply the actual pinned model identity, not just a mutable display name.
pub fn stage_cache_key(
    stage: &str,
    schema: u32,
    inputs: &[&str],
    model: &str,
    prompt: &str,
    options: &Value,
) -> Result<String> {
    let key =
        serde_json::to_vec(&json!([stage, schema, inputs, model, prompt, options])).map_err(err)?;
    Ok(hash(&key))
}

pub fn read_stage_cache(root: &Path, key: &str) -> Result<Option<Value>> {
    let path = entry_path(root, key, false)?;
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(err(error)),
        Ok(metadata) if !metadata.is_file() || is_link(&metadata) => {
            Err("缓存路径不是普通文件".into())
        }
        Ok(_) => {
            let raw = fs::read(path).map_err(err)?;
            let entry: Value = serde_json::from_slice(&raw).map_err(err)?;
            let payload = entry.get("payload").ok_or("缓存缺少内容")?;
            let payload_hash = hash(&serde_json::to_vec(payload).map_err(err)?);
            if entry["format"] != NAMESPACE || entry["key"] != key || entry["hash"] != payload_hash
            {
                return Err("缓存校验失败".into());
            }
            Ok(Some(payload.clone()))
        }
    }
}

pub fn write_stage_cache(root: &Path, key: &str, payload: &Value) -> Result<()> {
    let path = entry_path(root, key, true)?;
    if read_stage_cache(root, key)?.is_some() {
        return Ok(());
    }
    let payload_hash = hash(&serde_json::to_vec(payload).map_err(err)?);
    let temporary = path.with_extension(format!("{}.partial", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(err)?;
    let result = (|| {
        serde_json::to_writer(
            &mut file,
            &json!({
                "format": NAMESPACE, "key": key, "hash": payload_hash, "payload": payload,
            }),
        )
        .map_err(err)?;
        file.flush().map_err(err)?;
        file.sync_all().map_err(err)?;
        drop(file);
        match fs::hard_link(&temporary, path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                read_stage_cache(root, key)?
                    .ok_or("并发写入的缓存已不存在".to_string())
                    .map(|_| ())
            }
            Err(error) => Err(err(error)),
        }
    })();
    let _ = fs::remove_file(temporary);
    result
}

/// Remove only verified entries in the cache namespace. The caller serializes
/// cleanup against cache use and supplies all keys with active leases.
pub fn prune_stage_cache(root: &Path, active_keys: &HashSet<String>) -> Result<usize> {
    let directory = cache_directory(root, false)?;
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(err(error)),
    };
    let mut count = 0;
    for entry in entries {
        let entry = entry.map_err(err)?;
        let file_name = entry.file_name();
        let Some(key) = file_name
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
        else {
            continue;
        };
        if valid_key(key)
            && !active_keys.contains(key)
            && matches!(read_stage_cache(root, key), Ok(Some(_)))
        {
            fs::remove_file(entry.path()).map_err(err)?;
            count += 1;
        }
    }
    Ok(count)
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn entry_path(root: &Path, key: &str, create: bool) -> Result<PathBuf> {
    if !valid_key(key) {
        return Err("无效缓存键".into());
    }
    Ok(cache_directory(root, create)?.join(format!("{key}.json")))
}

fn cache_directory(root: &Path, create: bool) -> Result<PathBuf> {
    checked_dir(&checked_dir(root, "cache", create)?, NAMESPACE, create)
}
