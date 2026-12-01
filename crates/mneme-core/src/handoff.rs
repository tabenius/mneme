//! Hypomnema handoff model and validation. Handoff text is a claim, not proof.
//! Building and pushing bundles is host work; validating them is not.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const MAX_ITEMS: usize = 32;
pub const MAX_INPUT_BYTES: usize = 256 * 1024;
pub const MAX_TOTAL_INPUT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_GZIP_BYTES: usize = 256 * 1024;
pub const MAX_REQUEST_BYTES: usize = 512 * 1024;
pub const MAX_JSON_BYTES: usize = 3 * 1024 * 1024;
pub const PUSH_ENDPOINT: &str = "https://dash.ragbaz.cc/api/connector/hypomnema/push";
pub const MAX_TEXT_BYTES: usize = 16 * 1024;
pub const MAX_LIST_ITEMS: usize = 128;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Handoff {
    pub project: String,
    pub worktree: String,
    pub goal: String,
    pub state: String,
    pub open_files: Vec<String>,
    pub decisions: Vec<String>,
    pub blockers: Vec<String>,
    pub next_action: String,
    pub verify: Vec<String>,
    pub refs: Vec<String>,
    pub last_verified_at: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub project_key: String,
    pub worktree: String,
    pub goal: String,
    pub mvh_hash: String,
    pub size_bytes: usize,
    pub last_verified_at: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub schema: String,
    pub bundle_id: String,
    pub name: String,
    pub observed_at: u64,
    pub items: Vec<Item>,
    pub mvhs: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub schema: &'static str,
    pub bundle_id: String,
    pub item_count: usize,
    pub size_bytes: usize,
    pub sha256: String,
}

pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub fn valid_project(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key.as_bytes()[0].is_ascii_alphanumeric()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
}

pub fn text(value: &str) -> Result<()> {
    ensure!(
        !value.trim().is_empty() && value.len() <= MAX_TEXT_BYTES,
        "text must contain 1..{MAX_TEXT_BYTES} UTF-8 bytes and not be blank"
    );
    Ok(())
}

pub fn validate(handoff: &Handoff) -> Result<()> {
    ensure!(valid_project(&handoff.project), "invalid project key");
    for value in [
        &handoff.worktree,
        &handoff.goal,
        &handoff.state,
        &handoff.next_action,
    ] {
        text(value)?;
    }
    // Paths and references are inert strings: never resolve or read them.
    for list in [
        &handoff.open_files,
        &handoff.decisions,
        &handoff.blockers,
        &handoff.verify,
        &handoff.refs,
    ] {
        ensure!(
            list.len() <= MAX_LIST_ITEMS,
            "too many list entries (maximum {MAX_LIST_ITEMS})"
        );
        for value in list {
            text(value)?;
        }
    }
    Ok(())
}

pub fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Compact JSON with recursively lexicographically sorted object keys, no newline.
pub fn canonical_bytes(value: &serde_json::Value) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(value)?)
}
