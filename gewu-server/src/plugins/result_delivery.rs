//! Bounded, session/workspace-owned access to complete plugin results.
use anyhow::{Context, Result, ensure};
use gewu_core::types::SessionState;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Component, Path, PathBuf},
};

const MAX_INLINE_BYTES: usize = 12 * 1024;

async fn load(
    state: &SessionState,
    session: &str,
    workspace: &str,
    id: &str,
    pointer: &str,
) -> Result<Value> {
    ensure!(
        !id.is_empty()
            && id.len() <= 128
            && id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-'),
        "INVALID_RESULT_ID"
    );
    ensure!(
        pointer.len() <= 2048 && (pointer.is_empty() || pointer.starts_with('/')),
        "INVALID_POINTER"
    );
    let stored: Value = state
        .read::<Value>(session, &format!("gewu.plugin.result.{id}"))
        .await?
        .context("UNKNOWN_RESULT: no stored result for this session")?;
    ensure!(
        stored["workspaceId"] == workspace,
        "result belongs to another workspace"
    );
    let stored = gewu_core::redaction::redact_value(stored);
    let data = stored
        .get("result")
        .and_then(|result| result.get("data"))
        .cloned()
        .unwrap_or(stored);
    if pointer.is_empty() {
        return Ok(data);
    }
    data.pointer(pointer)
        .cloned()
        .with_context(|| format!("POINTER_NOT_FOUND: {pointer}"))
}

pub async fn read(
    state: &SessionState,
    session: &str,
    workspace: &str,
    id: &str,
    pointer: &str,
) -> Result<Value> {
    let value = load(state, session, workspace, id, pointer).await?;
    let bytes = serde_json::to_vec(&value)?.len();
    if bytes > MAX_INLINE_BYTES {
        return Ok(
            json!({"ok":true,"complete":false,"resultId":id,"pointer":pointer,"bytes":bytes,"limit":MAX_INLINE_BYTES,
            "next_action":{"tool":"plugin_result","args":{"action":"export","resultId":id,"pointer":pointer}}}),
        );
    }
    Ok(
        json!({"ok":true,"complete":true,"resultId":id,"pointer":pointer,"bytes":bytes,"value":value}),
    )
}

fn relative(destination: &str) -> Result<PathBuf> {
    let rest = destination
        .strip_prefix("workspace:///")
        .context("destination must use workspace:///")?;
    let decoded = percent_encoding::percent_decode_str(rest).decode_utf8()?;
    let path = Path::new(decoded.as_ref());
    ensure!(
        !decoded.is_empty()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "destination must be a contained relative path"
    );
    Ok(path.to_owned())
}

pub async fn export(
    state: &SessionState,
    session: &str,
    workspace: &str,
    root: &Path,
    id: &str,
    pointer: &str,
    destination: &str,
) -> Result<Value> {
    let value = load(state, session, workspace, id, pointer).await?;
    let bytes = serde_json::to_vec_pretty(&value)?;
    let root = root
        .canonicalize()
        .context("workspace root is unavailable")?;
    let target = root.join(relative(destination)?);
    let parent = target.parent().context("destination has no parent")?;
    // Check before creating directories, so an escaping symlink has no side effects.
    let ancestor = parent
        .ancestors()
        .find(|path| path.exists())
        .context("destination parent is unavailable")?;
    ensure!(
        ancestor.canonicalize()?.starts_with(&root),
        "destination escapes the workspace"
    );
    std::fs::create_dir_all(parent)?;
    ensure!(
        parent.canonicalize()?.starts_with(&root),
        "destination escapes the workspace"
    );
    if let Ok(meta) = target.symlink_metadata() {
        ensure!(
            meta.is_file() && !meta.file_type().is_symlink(),
            "destination must be a regular file"
        );
    }
    let receipt = |reused| {
        json!({"ok":true,"complete":true,"resultId":id,"pointer":pointer,"destination":destination,
        "bytes":bytes.len(),"sha256":format!("sha256:{:x}",Sha256::digest(&bytes)),"reused":reused})
    };
    if let Ok(existing) = std::fs::read(&target) {
        ensure!(
            existing == bytes,
            "OUTPUT_EXISTS: destination already contains different content"
        );
        return Ok(receipt(true));
    }
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(&target).map_err(|error| {
        if error.error.kind() == std::io::ErrorKind::AlreadyExists {
            anyhow::anyhow!("OUTPUT_EXISTS: destination was created concurrently")
        } else {
            anyhow::anyhow!(error)
        }
    })?;
    Ok(receipt(false))
}
