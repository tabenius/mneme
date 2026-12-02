//! Sealed snapshots (`mneme.sealed-snapshot.v1`): an index snapshot encrypted
//! to one X25519 public key, so it can leave the machine (backups, another
//! host, an operator's storage) without anyone on the way being able to read
//! the transcripts in it.
//!
//! Construction, chosen to match `rebekah.sealed-history.v1` so one person's
//! key family covers both:
//! - An ephemeral X25519 key agrees a secret with the recipient.
//! - `HKDF-SHA256(salt = epk || recipient, info = schema)` derives a 256-bit
//!   AES-GCM key.
//! - The plaintext is sealed in 64 KiB chunks (the STREAM construction). Each
//!   nonce is `prefix(7) || counter(u32 BE) || last(1)`, and each chunk's AAD
//!   is the SHA-256 of the header line. So reordering, truncation, extension
//!   and header edits all fail authentication.
//!
//! The header carries the plaintext snapshot's manifest (sha256, bytes,
//! counts, generation). After decryption the plaintext must hash to that
//! digest and pass `snapshot verify`, and a drill must find the same counts:
//! that is the "independently verified recovery".
use crate::archive;
use aes_gcm::{
    Aes256Gcm, Key, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use hkdf::Hkdf;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::Path,
};
use x25519_dalek::{PublicKey, StaticSecret};

pub const SCHEMA: &str = "mneme.sealed-snapshot.v1";
pub const SUITE: &str = "X25519-HKDF-SHA256-AES256GCM-STREAM64K";
const CHUNK: usize = 64 * 1024;
const TAG: usize = 16;
const MAX_HEADER: usize = 64 * 1024;

fn fingerprint(public: &[u8; 32]) -> String {
    hex(&Sha256::digest(public))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(out)
}

fn decode32(text: &str, what: &str) -> Result<[u8; 32]> {
    let raw = B64
        .decode(text.trim())
        .with_context(|| format!("{what} must be base64url"))?;
    raw.try_into()
        .map_err(|_| anyhow::anyhow!("{what} must be 32 bytes"))
}

fn create_private(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(path)
        .with_context(|| format!("create {} (it must not exist)", path.display()))
}

/// Write a new identity (private key) file and return its public key.
pub fn keygen(out: &Path) -> Result<Value> {
    let secret = StaticSecret::from(random::<32>()?);
    let public = PublicKey::from(&secret);
    let mut file = create_private(out)?;
    file.write_all(B64.encode(secret.to_bytes()).as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(json!({
        "schema": "mneme.sealed-identity.v1",
        "identity_file": out,
        "public_key": B64.encode(public.as_bytes()),
        "fingerprint": fingerprint(public.as_bytes()),
    }))
}

fn read_identity(path: &Path) -> Result<StaticSecret> {
    let meta = fs::symlink_metadata(path).context("identity file")?;
    ensure!(
        meta.file_type().is_file(),
        "identity must be a regular file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "identity file must be owner-only (chmod 600)"
        );
    }
    ensure!(meta.len() <= 256, "identity file too large");
    Ok(StaticSecret::from(decode32(
        &fs::read_to_string(path)?,
        "identity",
    )?))
}

fn derive(shared: &[u8; 32], epk: &[u8; 32], recipient: &[u8; 32]) -> Result<Aes256Gcm> {
    ensure!(shared.iter().any(|b| *b != 0), "degenerate shared secret");
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(epk);
    salt[32..].copy_from_slice(recipient);
    let mut key = [0u8; 32];
    Hkdf::<Sha256>::new(Some(&salt), shared)
        .expand(SCHEMA.as_bytes(), &mut key)
        .map_err(|_| anyhow::anyhow!("hkdf"))?;
    Ok(Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key)))
}

fn nonce(prefix: &[u8; 7], counter: u32, last: bool) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..7].copy_from_slice(prefix);
    n[7..11].copy_from_slice(&counter.to_be_bytes());
    n[11] = u8::from(last);
    n
}

/// Read up to `buf.len()` bytes, short only at end of input.
fn fill(reader: &mut impl Read, buf: &mut [u8]) -> Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match reader.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Seal a verified plaintext snapshot to `recipient` (base64url X25519).
pub fn seal(plain: &Path, manifest: &Value, recipient_b64: &str, out: &Path) -> Result<Value> {
    let recipient = decode32(recipient_b64, "recipient public key")?;
    let ephemeral = StaticSecret::from(random::<32>()?);
    let epk = PublicKey::from(&ephemeral);
    let shared = ephemeral.diffie_hellman(&PublicKey::from(recipient));
    let cipher = derive(shared.as_bytes(), epk.as_bytes(), &recipient)?;
    let prefix = random::<7>()?;
    let inner: Value = [
        "schema",
        "mneme_version",
        "index_user_version",
        "generation",
        "bytes",
        "sha256",
        "counts",
        "integrity",
    ]
    .iter()
    .map(|k| (k.to_string(), manifest[*k].clone()))
    .collect::<serde_json::Map<_, _>>()
    .into();
    let header = json!({
        "schema": SCHEMA,
        "suite": SUITE,
        "recipient": fingerprint(&recipient),
        "epk": B64.encode(epk.as_bytes()),
        "nonce_prefix": B64.encode(prefix),
        "chunk_size": CHUNK,
        "snapshot": inner,
    });
    let mut line = serde_json::to_vec(&header)?;
    line.push(b'\n');
    let aad = Sha256::digest(&line);

    let mut input = File::open(plain)?;
    let mut output = create_private(out)?;
    output.write_all(&line)?;
    let mut buf = vec![0u8; CHUNK];
    let mut next = vec![0u8; CHUNK];
    let mut len = fill(&mut input, &mut buf)?;
    let mut counter: u32 = 0;
    loop {
        // Look ahead one chunk so the final one (possibly empty) is flagged.
        let next_len = if len == CHUNK {
            fill(&mut input, &mut next)?
        } else {
            0
        };
        let last = len < CHUNK || next_len == 0;
        let sealed = cipher
            .encrypt(
                Nonce::from_slice(&nonce(&prefix, counter, last)),
                Payload {
                    msg: &buf[..len],
                    aad: &aad,
                },
            )
            .map_err(|_| anyhow::anyhow!("encrypt"))?;
        output.write_all(&sealed)?;
        if last {
            break;
        }
        counter = counter.checked_add(1).context("snapshot too large")?;
        std::mem::swap(&mut buf, &mut next);
        len = next_len;
    }
    output.sync_all()?;
    let (sha256, bytes) = archive::sha256_file(out)?;
    Ok(json!({
        "schema": SCHEMA,
        "path": out,
        "bytes": bytes,
        "sha256": sha256,
        "recipient": header["recipient"],
        "snapshot": header["snapshot"],
    }))
}

/// Read and check a sealed file's header without any key. Read-only.
pub fn header(path: &Path) -> Result<Value> {
    let mut reader = BufReader::new(File::open(path)?);
    Ok(read_header(&mut reader)?.0)
}

fn read_header(reader: &mut BufReader<File>) -> Result<(Value, Vec<u8>)> {
    let mut line = Vec::new();
    reader
        .by_ref()
        .take(MAX_HEADER as u64)
        .read_until(b'\n', &mut line)?;
    ensure!(line.ends_with(b"\n"), "missing or oversized header");
    let header: Value = serde_json::from_slice(&line).context("header is not JSON")?;
    ensure!(header["schema"] == SCHEMA, "not a {SCHEMA} file");
    ensure!(header["suite"] == SUITE, "unknown suite");
    ensure!(header["chunk_size"] == CHUNK, "unsupported chunk size");
    ensure!(
        header["snapshot"]["schema"] == archive::SNAPSHOT_SCHEMA,
        "sealed content is not a {}",
        archive::SNAPSHOT_SCHEMA
    );
    Ok((header, line))
}

/// Decrypt to a new owner-only file, then require the plaintext to hash to
/// the sealed manifest's digest and pass `snapshot verify`.
pub fn open(sealed: &Path, identity: &Path, out: &Path) -> Result<Value> {
    let secret = read_identity(identity)?;
    let public = PublicKey::from(&secret);
    let mut reader = BufReader::new(File::open(sealed)?);
    let (header, line) = read_header(&mut reader)?;
    ensure!(
        header["recipient"] == fingerprint(public.as_bytes()),
        "sealed to a different key ({})",
        header["recipient"]
    );
    let epk = decode32(header["epk"].as_str().unwrap_or_default(), "epk")?;
    let prefix: [u8; 7] = B64
        .decode(header["nonce_prefix"].as_str().unwrap_or_default())?
        .try_into()
        .map_err(|_| anyhow::anyhow!("bad nonce prefix"))?;
    let shared = secret.diffie_hellman(&PublicKey::from(epk));
    let cipher = derive(shared.as_bytes(), &epk, public.as_bytes())?;
    let aad = Sha256::digest(&line);

    let written = (|| -> Result<()> {
        let mut output = create_private(out)?;
        let mut buf = vec![0u8; CHUNK + TAG];
        let mut next = vec![0u8; CHUNK + TAG];
        let mut len = fill(&mut reader, &mut buf)?;
        let mut counter: u32 = 0;
        loop {
            ensure!(len >= TAG, "sealed snapshot truncated");
            // Mirror the sealer's look-ahead: a chunk is the last one exactly
            // when nothing follows it. The last flag is in the nonce, so a
            // truncated or extended file fails authentication.
            let next_len = if len == CHUNK + TAG {
                fill(&mut reader, &mut next)?
            } else {
                0
            };
            let last = next_len == 0;
            let plain = cipher
                .decrypt(
                    Nonce::from_slice(&nonce(&prefix, counter, last)),
                    Payload {
                        msg: &buf[..len],
                        aad: &aad,
                    },
                )
                .map_err(|_| {
                    anyhow::anyhow!(
                        "sealed snapshot failed authentication (altered, truncated or wrong key)"
                    )
                })?;
            output.write_all(&plain)?;
            if last {
                break;
            }
            counter = counter.checked_add(1).context("snapshot too large")?;
            std::mem::swap(&mut buf, &mut next);
            len = next_len;
        }
        output.sync_all()?;
        Ok(())
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(out);
        return Err(error);
    }
    let expected = header["snapshot"]["sha256"].as_str().unwrap_or_default();
    let manifest = match archive::verify(out, Some(expected)) {
        Ok(manifest) => manifest,
        Err(error) => {
            let _ = fs::remove_file(out);
            return Err(error.context("decrypted snapshot did not verify"));
        }
    };
    Ok(json!({ "schema": SCHEMA, "opened_to": out, "snapshot": manifest }))
}

/// Recovery drill: open a sealed snapshot into a private scratch directory,
/// restore it as a fresh index through the normal owner path, then check the
/// restored index independently of the snapshot verifier (its own counts, and
/// a real query). Nothing is left behind; the live index is never touched.
pub fn drill(sealed: &Path, identity: &Path) -> Result<Value> {
    let started = std::time::Instant::now();
    let scratch = tempfile::Builder::new().prefix("mneme-drill-").tempdir()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(scratch.path(), fs::Permissions::from_mode(0o700))?;
    }
    let (sealed_sha256, sealed_bytes) = archive::sha256_file(sealed)?;
    let header = header(sealed)?;
    let plain = scratch.path().join("snapshot.sqlite");
    let opened = open(sealed, identity, &plain)?;
    let store = crate::store::Store {
        path: scratch.path().join("restored").join("index.sqlite"),
    };
    archive::restore(&plain, &store, header["snapshot"]["sha256"].as_str())?;
    let restored = rusqlite::Connection::open_with_flags(
        &store.path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let count = |sql: &str| -> Result<i64> { Ok(restored.query_row(sql, [], |r| r.get(0))?) };
    let found = json!({
        "sessions": count("SELECT count(*) FROM sessions WHERE deleted=0")?,
        "messages": count("SELECT count(*) FROM messages")?,
        "tool_runs": count("SELECT count(*) FROM tool_runs")?,
    });
    let quick: String = restored.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    drop(restored);
    let sealed_counts = &header["snapshot"]["counts"];
    let mismatched: Vec<&str> = ["sessions", "messages", "tool_runs"]
        .into_iter()
        .filter(|k| found[*k] != sealed_counts[*k])
        .collect();
    // The restored index must also answer through the query path agents use.
    let listed = store.query(
        "history_list_sessions",
        &crate::store::Query {
            limit: Some(1),
            ..Default::default()
        },
    )?;
    let queryable = listed["items"].is_array();
    let ok = quick == "ok" && mismatched.is_empty() && queryable;
    let report = json!({
        "schema": "mneme.recovery-drill.v1",
        "ok": ok,
        "sealed": {"sha256": sealed_sha256, "bytes": sealed_bytes, "recipient": header["recipient"]},
        "snapshot": {"sha256": opened["snapshot"]["sha256"], "generation": opened["snapshot"]["generation"], "counts": sealed_counts},
        "restored": {"counts": found, "quick_check": quick, "queryable": queryable, "mismatched": mismatched},
        "duration_ms": started.elapsed().as_millis() as u64,
        "note": "Proves this file decrypts with this identity and restores to a working index with the sealed counts. It does not prove the index is complete or that its history is true.",
    });
    ensure!(ok, "recovery drill failed: {report}");
    Ok(report)
}
