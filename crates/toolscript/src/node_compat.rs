//! Rust-backed native primitives for ToolScript's lightweight Node-compatible API layer.
//!
//! Pure computation helpers (`crypto`, `base64`, bounded `sleep`) run directly in Rust.
//! Filesystem access is strictly **read-only** and canonicalized inside the configured
//! `workspace_root`; write/delete operations are intentionally rejected here so scripts
//! must go through `await tools.call("Write" | "Edit", ...)` and never bypass
//! `PermissionManager` or hooks.

use base64::{engine::general_purpose::STANDARD as BASE64_STD, Engine as _};
use md5::Md5;
use rand::RngCore;
use serde_json::{json, Value};
use sha2::{Digest, Sha256, Sha512};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

const MAX_RANDOM_BYTES: usize = 64 * 1024;
const MAX_READ_FILE_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) fn crypto_random_uuid() -> String {
    Uuid::new_v4().to_string()
}

pub(crate) fn crypto_random_bytes_b64(len: usize) -> Result<String, String> {
    if len > MAX_RANDOM_BYTES {
        return Err(format!(
            "randomBytes length {len} exceeds the {MAX_RANDOM_BYTES}-byte limit"
        ));
    }
    let mut buf = vec![0u8; len];
    rand::thread_rng().fill_bytes(&mut buf);
    Ok(BASE64_STD.encode(buf))
}

pub(crate) fn crypto_hash_hex(algorithm: &str, data_b64: &str) -> Result<String, String> {
    let bytes = BASE64_STD
        .decode(data_b64.as_bytes())
        .map_err(|e| format!("invalid base64 input: {e}"))?;
    match algorithm.to_ascii_lowercase().as_str() {
        "sha256" | "sha-256" => Ok(hex::encode(Sha256::digest(&bytes))),
        "sha512" | "sha-512" => Ok(hex::encode(Sha512::digest(&bytes))),
        "md5" => Ok(hex::encode(Md5::digest(&bytes))),
        other => Err(format!(
            "unsupported hash algorithm '{other}' (supported: sha256, sha512, md5)"
        )),
    }
}

pub(crate) fn base64_encode_bytes(bytes: &[u8]) -> String {
    BASE64_STD.encode(bytes)
}

pub(crate) fn base64_decode_bytes(text: &str) -> Result<Vec<u8>, String> {
    let cleaned: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    BASE64_STD
        .decode(cleaned.as_bytes())
        .map_err(|e| format!("invalid base64: {e}"))
}

/// Resolves `raw_path` relative to `workspace_root` and verifies the canonical target
/// stays strictly inside the canonical `workspace_root`.
fn resolve_sandboxed_path(workspace_root: &Path, raw_path: &str) -> Result<PathBuf, String> {
    if raw_path.is_empty() || raw_path.contains('\0') {
        return Err("invalid path".into());
    }
    let root_canon = workspace_root
        .canonicalize()
        .map_err(|e| format!("workspace root is unavailable: {e}"))?;

    let req = Path::new(raw_path);
    let joined = if req.is_absolute() {
        req.to_path_buf()
    } else {
        root_canon.join(req)
    };

    // Quick lexical check for obvious parent traversal before hitting disk.
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    if !normalized.starts_with(&root_canon) {
        return Err(format!(
            "access denied: '{raw_path}' escapes the workspace directory"
        ));
    }

    let target_canon = normalized
        .canonicalize()
        .map_err(|e| format!("cannot access '{raw_path}': {e}"))?;
    if !target_canon.starts_with(&root_canon) {
        return Err(format!(
            "access denied: '{raw_path}' resolves outside the workspace directory"
        ));
    }
    Ok(target_canon)
}

/// Executes one read-only sandboxed filesystem operation and returns a JSON envelope
/// `{ok: true, value: ...}` or `{ok: false, error: "..."}`.
pub(crate) fn fs_read_op(workspace_root: Option<&Path>, op: &str, raw_path: &str) -> Value {
    let Some(root) = workspace_root else {
        return json!({
            "ok": false,
            "error": "fs sandbox is unavailable (no workspace root configured); use await tools.call(\"Read\", ...) instead"
        });
    };

    match op {
        "exists" => match resolve_sandboxed_path(root, raw_path) {
            Ok(p) => json!({ "ok": true, "value": p.exists() }),
            Err(_) => json!({ "ok": true, "value": false }),
        },
        "readFile" => match resolve_sandboxed_path(root, raw_path) {
            Ok(p) => match std::fs::metadata(&p) {
                Ok(meta) if !meta.is_file() => json!({
                    "ok": false,
                    "error": format!("'{raw_path}' is not a regular file")
                }),
                Ok(meta) if meta.len() > MAX_READ_FILE_BYTES => json!({
                    "ok": false,
                    "error": format!("file '{raw_path}' ({} bytes) exceeds the {MAX_READ_FILE_BYTES}-byte fs.readFileSync limit", meta.len())
                }),
                Ok(_) => match std::fs::read(&p) {
                    Ok(bytes) => json!({ "ok": true, "value": BASE64_STD.encode(bytes) }),
                    Err(e) => json!({ "ok": false, "error": format!("read failed: {e}") }),
                },
                Err(e) => json!({ "ok": false, "error": format!("stat failed: {e}") }),
            },
            Err(err) => json!({ "ok": false, "error": err }),
        },
        "readdir" => match resolve_sandboxed_path(root, raw_path) {
            Ok(p) => match std::fs::read_dir(&p) {
                Ok(entries) => {
                    let mut names = Vec::new();
                    for entry in entries.flatten() {
                        if let Some(name) = entry.file_name().to_str() {
                            names.push(name.to_owned());
                        }
                    }
                    names.sort();
                    json!({ "ok": true, "value": names })
                }
                Err(e) => json!({ "ok": false, "error": format!("readdir failed: {e}") }),
            },
            Err(err) => json!({ "ok": false, "error": err }),
        },
        "stat" => match resolve_sandboxed_path(root, raw_path) {
            Ok(p) => match std::fs::metadata(&p) {
                Ok(meta) => {
                    let mtime_ms = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    json!({
                        "ok": true,
                        "value": {
                            "size": meta.len(),
                            "isFile": meta.is_file(),
                            "isDirectory": meta.is_dir(),
                            "mtimeMs": mtime_ms,
                        }
                    })
                }
                Err(e) => json!({ "ok": false, "error": format!("stat failed: {e}") }),
            },
            Err(err) => json!({ "ok": false, "error": err }),
        },
        other => json!({
            "ok": false,
            "error": format!("unsupported fs operation '{other}'; for writes use await tools.call(\"Write\" or \"Edit\", ...)")
        }),
    }
}
