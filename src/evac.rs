//! Explicit-input Hypomnema producer. Handoff text is a claim, not proof.
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, GzBuilder};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub use mneme_core::handoff::*;

pub fn build(inputs: &[PathBuf], output: &Path, name: &str, observed_at: u64) -> Result<Summary> {
    ensure!(
        (1..=MAX_ITEMS).contains(&inputs.len()),
        "expected 1..{MAX_ITEMS} inputs"
    );
    ensure!(valid_key(name), "invalid bundle name");
    let mut mvhs = BTreeMap::new();
    let mut total = 0;
    for path in inputs {
        ensure!(
            std::fs::symlink_metadata(path)?.file_type().is_file(),
            "input must be a regular file, not a symlink"
        );
        let file = File::open(path).context("open handoff input")?;
        ensure!(file.metadata()?.is_file(), "input must be a regular file");
        let mut bytes = Vec::new();
        file.take(MAX_INPUT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= MAX_INPUT_BYTES,
            "handoff exceeds {MAX_INPUT_BYTES} bytes"
        );
        total += bytes.len();
        ensure!(
            total <= MAX_TOTAL_INPUT_BYTES,
            "inputs exceed {MAX_TOTAL_INPUT_BYTES} total bytes"
        );
        let handoff: Handoff =
            serde_json::from_slice(&bytes).context("invalid handoff JSON/schema")?;
        validate(&handoff).context("invalid handoff fields")?;
        ensure!(
            !crate::evac_draft::is_draft(&handoff.blockers),
            "{} is an unreviewed draft: review it and delete its UNREVIEWED DRAFT blocker first",
            path.display()
        );
        let key = handoff.project.clone();
        ensure!(!mvhs.contains_key(&key), "duplicate project key");
        mvhs.insert(key, serde_json::to_value(handoff)?);
    }
    let mut items = Vec::new();
    for (key, value) in &mvhs {
        let handoff: Handoff = serde_json::from_value(value.clone())?;
        let bytes = canonical_bytes(value)?;
        items.push(Item {
            project_key: key.clone(),
            worktree: handoff.worktree,
            goal: handoff.goal,
            mvh_hash: sha256(&bytes),
            size_bytes: bytes.len(),
            last_verified_at: handoff.last_verified_at,
        });
    }
    let mut bundle = Bundle {
        schema: "hypomnema.bundle.v1".into(),
        bundle_id: String::new(),
        name: name.into(),
        observed_at,
        items,
        mvhs,
    };
    // ID commits to every payload field; hash the envelope with an empty ID.
    let identity = canonical_bytes(&serde_json::to_value(&bundle)?)?;
    bundle.bundle_id = sha256(&identity);
    let json = canonical_bytes(&serde_json::to_value(&bundle)?)?;
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .operating_system(255)
        .write(Vec::new(), Compression::default());
    encoder.write_all(&json)?;
    let compressed = encoder.finish()?;
    ensure!(
        compressed.len() <= MAX_GZIP_BYTES,
        "bundle exceeds {MAX_GZIP_BYTES} compressed bytes"
    );
    let summary = Summary {
        schema: "hypomnema.bundle.v1",
        bundle_id: bundle.bundle_id,
        item_count: bundle.items.len(),
        size_bytes: compressed.len(),
        sha256: sha256(&compressed),
    };
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // tempfile uses mode 0600 on Unix. Publish only after validation/compression;
    // persist_noclobber rejects existing files and symlinks, without truncation.
    let mut temp =
        tempfile::NamedTempFile::new_in(parent).context("create private bundle temporary file")?;
    temp.write_all(&compressed)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(output)
        .context("publish bundle (destination must not exist)")?;
    Ok(summary)
}

pub fn bounded_file(path: &Path, max: usize) -> Result<Vec<u8>> {
    ensure!(
        std::fs::symlink_metadata(path)?.file_type().is_file(),
        "expected regular file, not symlink"
    );
    let file = File::open(path).context("open explicit input")?;
    ensure!(file.metadata()?.is_file(), "expected regular file");
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= max, "explicit input exceeds {max} bytes");
    Ok(bytes)
}

/// Only the production endpoint or literal loopback IPs may receive credentials.
fn push_url(endpoint: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(endpoint).context("invalid push endpoint")?;
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "endpoint must not contain credentials, query, or fragment"
    );
    let loopback = url
        .host_str()
        .and_then(|h| h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback());
    ensure!(
        endpoint == PUSH_ENDPOINT
            || (loopback
                && matches!(url.scheme(), "http" | "https")
                && url.path() == "/api/connector/hypomnema/push"),
        "push endpoint must be Dash or a literal loopback test endpoint"
    );
    Ok(url)
}

/// A plain bearer token in an explicitly selected, owner-only regular file.
/// No environment fallback, no JSON wrapper and no logging of the contents.
pub fn read_credential_file(path: &Path) -> Result<String> {
    let secret = bounded_file(path, 4096)?;
    let token = std::str::from_utf8(&secret)
        .context("credential must be UTF-8")?
        .trim();
    ensure!(
        !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
        "invalid bearer credential"
    );
    Ok(token.to_owned())
}

/// Bounded, read-only validation shared by `verify` and `push`.
/// No credentials, network, source files or recovery commands are involved.
fn inspect_bundle(bundle_path: &Path) -> Result<(Summary, Bundle, Vec<u8>)> {
    let compressed = bounded_file(bundle_path, MAX_GZIP_BYTES)?;
    let mut json = Vec::new();
    flate2::read::GzDecoder::new(compressed.as_slice())
        .take(MAX_JSON_BYTES as u64 + 1)
        .read_to_end(&mut json)
        .context("decode bundle gzip")?;
    ensure!(
        json.len() <= MAX_JSON_BYTES,
        "decompressed bundle exceeds limit"
    );
    let mut bundle: Bundle = serde_json::from_slice(&json).context("invalid bundle JSON")?;
    ensure!(
        bundle.schema == "hypomnema.bundle.v1",
        "invalid bundle schema"
    );
    ensure!(
        valid_key(&bundle.bundle_id) && (2..=64).contains(&bundle.bundle_id.len()),
        "invalid bundle ID"
    );
    let id = std::mem::take(&mut bundle.bundle_id);
    ensure!(
        id == sha256(&canonical_bytes(&serde_json::to_value(&bundle)?)?),
        "bundle ID integrity mismatch"
    );
    bundle.bundle_id = id;
    ensure!(
        valid_key(&bundle.name)
            && (1..=MAX_ITEMS).contains(&bundle.items.len())
            && bundle.items.len() == bundle.mvhs.len(),
        "invalid bundle metadata"
    );
    let mut seen = std::collections::BTreeSet::new();
    for item in &bundle.items {
        ensure!(
            valid_project(&item.project_key) && seen.insert(&item.project_key),
            "invalid or duplicate project key"
        );
        let value = bundle.mvhs.get(&item.project_key).context("missing MVH")?;
        let handoff: Handoff = serde_json::from_value(value.clone()).context("invalid MVH")?;
        validate(&handoff)?;
        let bytes = canonical_bytes(value)?;
        ensure!(
            handoff.project == item.project_key
                && handoff.worktree == item.worktree
                && handoff.goal == item.goal
                && handoff.last_verified_at == item.last_verified_at
                && item.size_bytes == bytes.len()
                && item.mvh_hash == sha256(&bytes),
            "item integrity mismatch"
        );
        // A bundle must never carry a draft nobody reviewed.
        ensure!(
            !crate::evac_draft::is_draft(&handoff.blockers),
            "bundle contains an unreviewed draft handoff"
        );
    }
    ensure!(seen.len() == bundle.mvhs.len(), "unreferenced MVH");
    let summary = Summary {
        schema: "hypomnema.bundle.v1",
        bundle_id: bundle.bundle_id.clone(),
        item_count: bundle.items.len(),
        size_bytes: compressed.len(),
        sha256: sha256(&compressed),
    };
    Ok((summary, bundle, compressed))
}

/// Read-only producer-side verification. RebSync uses this report before
/// staging or forwarding a reviewed bundle; it establishes byte integrity
/// only, never authenticity or truth of the handoff claims.
pub fn verify(bundle_path: &Path) -> Result<Summary> {
    let (summary, _, _) = inspect_bundle(bundle_path)?;
    Ok(summary)
}

/// Explicit upload, never invoked by build/collect/MCP. No retries or redirects.
pub async fn push(bundle_path: &Path, credential_file: &Path, endpoint: &str) -> Result<Summary> {
    let url = push_url(endpoint)?;
    let (summary, bundle, compressed) = inspect_bundle(bundle_path)?;
    let body = serde_json::to_vec(&serde_json::json!({
        "schema": bundle.schema, "bundle_id": bundle.bundle_id, "name": bundle.name,
        "observed_at": bundle.observed_at, "items": bundle.items,
        "data": STANDARD.encode(&compressed)
    }))?;
    ensure!(
        body.len() <= MAX_REQUEST_BYTES,
        "push request exceeds {MAX_REQUEST_BYTES} bytes"
    );
    // Plain bearer token in an explicitly selected file; never log its contents.
    let token = read_credential_file(credential_file)?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let response = client
        .post(url)
        .bearer_auth(token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("push transport failed"))?;
    // Never print remote response bodies (which may echo submitted private text).
    ensure!(
        response.status().is_success(),
        "push rejected (HTTP {})",
        response.status().as_u16()
    );
    Ok(summary)
}
