use anyhow::Result;
use chrono::Utc;
use std::io::{Read, Write};
use std::path::PathBuf;
use zip::ZipWriter;
use zip::write::FileOptions;

use crate::evac_auto::scanner;
use crate::evac_auto::secrets::scrub_mvh;
use crate::evac_auto::types::Mvh;

#[derive(serde::Serialize)]
struct Item {
    project_key: String,
    worktree: String,
    goal: String,
    mvh_hash: String,
    size_bytes: usize,
    last_verified_at: i64,
}

#[derive(serde::Serialize)]
struct Manifest {
    schema: String,
    bundle_id: String,
    name: String,
    observed_at: i64,
    items: Vec<Item>,
}

fn sha256_hex(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(b))
}

fn canonical(b: &serde_json::Value) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(b)?)
}

/// Verify the exact archive bytes against its manifest before sending anything.
pub fn verify_zip(bytes: &[u8], manifest: &serde_json::Value) -> Result<()> {
    anyhow::ensure!(bytes.len() <= 256 * 1024, "bundle exceeds 256 KiB");
    anyhow::ensure!(
        manifest["schema"] == "hypomnema.bundle.v1",
        "invalid bundle schema"
    );
    let items = manifest["items"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing items"))?;
    anyhow::ensure!(
        !items.is_empty() && items.len() <= 32,
        "expected 1..32 items"
    );
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    let embedded = archive.by_name("bundle.json").is_ok();
    anyhow::ensure!(
        archive.len() == items.len() + usize::from(embedded),
        "archive item count mismatch"
    );
    if embedded {
        let mut entry = archive.by_name("bundle.json")?;
        let mut bytes = Vec::new();
        (&mut entry).take(65537).read_to_end(&mut bytes)?;
        anyhow::ensure!(
            bytes.len() <= 65536
                && serde_json::from_slice::<serde_json::Value>(&bytes)? == *manifest,
            "embedded manifest mismatch"
        );
    }
    let mut seen = std::collections::BTreeSet::new();
    for item in items {
        let project = item["project_key"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing project key"))?;
        anyhow::ensure!(seen.insert(project), "duplicate project key");
        let mut entry = archive.by_name(&format!("mvhs/{project}.json"))?;
        anyhow::ensure!(entry.size() <= 256 * 1024, "MVH exceeds size limit");
        let mut content = Vec::new();
        (&mut entry)
            .take(256 * 1024 + 1)
            .read_to_end(&mut content)?;
        anyhow::ensure!(content.len() <= 256 * 1024, "MVH exceeds size limit");
        anyhow::ensure!(
            item["size_bytes"].as_u64() == Some(content.len() as u64)
                && item["mvh_hash"].as_str() == Some(sha256_hex(&content).as_str()),
            "MVH integrity mismatch"
        );
        let mvh: Mvh = serde_json::from_slice(&content)?;
        mvh.validate()?;
        anyhow::ensure!(
            mvh.project == project
                && item["goal"] == mvh.goal
                && item["worktree"] == mvh.worktree
                && item["last_verified_at"] == mvh.last_verified_at,
            "MVH metadata mismatch"
        );
    }
    Ok(())
}

pub fn build(
    projects_filter: Option<String>,
    out_dir: String,
    dry_run: bool,
) -> Result<serde_json::Value> {
    let out_path = PathBuf::from(shellexpand::tilde(&out_dir).as_ref());

    let worktrees = scanner::list_worktrees()?;
    let mut mvhs: Vec<Mvh> = Vec::new();
    for wt in &worktrees {
        let mut mvh = scanner::scan_project(wt)?;
        if let Some(ref f) = projects_filter {
            let keys: Vec<String> = f
                .split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect();
            if !keys.is_empty() && !keys.contains(&mvh.project) {
                continue;
            }
        }
        mvh = scrub_mvh(mvh)?;
        mvh.validate()?;
        mvhs.push(mvh);
    }
    if dry_run {
        println!("{}", serde_json::to_string_pretty(&mvhs)?);
        return Ok(serde_json::json!({"dry_run": true, "count": mvhs.len()}));
    }
    anyhow::ensure!(
        !mvhs.is_empty() && mvhs.len() <= 32,
        "expected 1..32 handoffs"
    );
    let mut seen = std::collections::BTreeSet::new();
    for mvh in &mvhs {
        anyhow::ensure!(seen.insert(&mvh.project), "duplicate project key");
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&out_path)?;
    anyhow::ensure!(
        std::fs::symlink_metadata(&out_path)?.file_type().is_dir(),
        "bundle directory must not be a symlink"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        anyhow::ensure!(
            std::fs::metadata(&out_path)?.permissions().mode() & 0o077 == 0,
            "bundle directory must be private (chmod 700)"
        );
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(out_path.join(".build.lock"))?;
    fs2::FileExt::try_lock_exclusive(&lock)
        .map_err(|_| anyhow::anyhow!("another Hypomnema build is publishing"))?;
    let fingerprint = sha256_hex(&canonical(
        &serde_json::json!({"format":"selfcontained-v1","mvhs":mvhs}),
    )?);
    let current_path = out_path.join("current.json");
    if let Ok(bytes) = std::fs::read(&current_path)
        && let Ok(current) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && current["fingerprint"] == fingerprint
        && let (Some(bundle), Some(manifest)) =
            (current["bundle"].as_str(), current["manifest"].as_str())
        && let (Ok(raw), Ok(metadata)) = (std::fs::read(bundle), std::fs::read(manifest))
        && let Ok(manifest) = serde_json::from_slice(&metadata)
        && verify_zip(&raw, &manifest).is_ok()
    {
        return Ok(
            serde_json::json!({"unchanged":true,"bundle":bundle,"manifest":current["manifest"],"projects":mvhs.len(),"size_bytes":raw.len()}),
        );
    }
    let ts = Utc::now().format("%Y%m%d-%H%M%S-%f").to_string();
    let bundle_id = format!("evac-{}", ts);
    let bundle_path = out_path.join(format!("{}.zip", bundle_id));
    let manifest_path = out_path.join(format!("{bundle_id}.json"));

    let mut items = Vec::new();
    for mvh in &mvhs {
        let v = serde_json::to_value(mvh)?;
        let bytes = canonical(&v)?;
        items.push(Item {
            project_key: mvh.project.clone(),
            worktree: mvh.worktree.clone(),
            goal: mvh.goal.clone(),
            mvh_hash: sha256_hex(&bytes),
            size_bytes: bytes.len(),
            last_verified_at: mvh.last_verified_at,
        });
    }
    let manifest = Manifest {
        schema: "hypomnema.bundle.v1".into(),
        bundle_id: bundle_id.clone(),
        name: "evac".into(),
        observed_at: Utc::now().timestamp(),
        items,
    };
    let mut file = tempfile::NamedTempFile::new_in(&out_path)?;
    let mut zip = ZipWriter::new(file.as_file_mut());
    let opts = FileOptions::<()>::default().compression_method(zip::CompressionMethod::Deflated);
    for mvh in &mvhs {
        zip.start_file(format!("mvhs/{}.json", mvh.project), opts)?;
        zip.write_all(&canonical(&serde_json::to_value(mvh)?)?)?;
    }
    zip.start_file("bundle.json", opts)?;
    zip.write_all(&serde_json::to_vec(&manifest)?)?;
    zip.finish()?;
    anyhow::ensure!(
        file.as_file().metadata()?.len() <= 256 * 1024,
        "bundle exceeds 256 KiB"
    );
    file.as_file().sync_all()?;
    file.persist_noclobber(&bundle_path)?;
    let mut manifest_file = tempfile::NamedTempFile::new_in(&out_path)?;
    manifest_file.write_all(serde_json::to_string_pretty(&manifest)?.as_bytes())?;
    manifest_file.as_file().sync_all()?;
    manifest_file.persist(&manifest_path)?;
    // One authoritative publication point for a complete immutable generation.
    let current = serde_json::json!({"fingerprint":fingerprint,"bundle":std::fs::canonicalize(&bundle_path)?,"manifest":std::fs::canonicalize(&manifest_path)?});
    let mut current_file = tempfile::NamedTempFile::new_in(&out_path)?;
    current_file.write_all(&serde_json::to_vec(&current)?)?;
    current_file.as_file().sync_all()?;
    current_file.persist(current_path)?;
    // Compatibility manifest; push uses current.json, never this mutable pair.
    let mut compatibility = tempfile::NamedTempFile::new_in(&out_path)?;
    compatibility.write_all(&serde_json::to_vec(&manifest)?)?;
    compatibility.persist(out_path.join("bundle.json"))?;
    let latest = out_path.join("evac-latest.zip");
    #[cfg(unix)]
    {
        anyhow::ensure!(
            !latest.exists() || std::fs::symlink_metadata(&latest)?.file_type().is_symlink(),
            "latest path must not replace a regular file"
        );
        let temp = tempfile::tempdir_in(&out_path)?;
        let link = temp.path().join("latest");
        std::os::unix::fs::symlink(std::fs::canonicalize(&bundle_path)?, &link)?;
        std::fs::rename(link, &latest)?;
    }
    let sz = std::fs::metadata(&bundle_path)?.len();
    prune_generations(&out_path, &bundle_id)?;
    println!(
        "built {} ({} projects, {} bytes)",
        bundle_path.display(),
        mvhs.len(),
        sz
    );
    Ok(
        serde_json::json!({"bundle": bundle_path.to_string_lossy(), "manifest": manifest_path.to_string_lossy(), "projects": mvhs.len(), "size_bytes": sz}),
    )
}

fn prune_generations(out: &std::path::Path, current: &str) -> Result<()> {
    let mut generations = Vec::new();
    for entry in std::fs::read_dir(out)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        if !id.starts_with("evac-")
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || b"evac-".contains(&b))
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        if entry.metadata()?.len() > 64 * 1024 {
            continue;
        }
        let Ok(manifest) =
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(entry.path())?)
        else {
            continue;
        };
        if manifest["schema"] == "hypomnema.bundle.v1" && manifest["bundle_id"] == id {
            generations.push(id.to_owned());
        }
    }
    generations.sort();
    generations.reverse();
    for id in generations.into_iter().skip(20).filter(|id| id != current) {
        let archive = out.join(format!("{id}.zip"));
        if let Ok(metadata) = std::fs::symlink_metadata(&archive)
            && metadata.file_type().is_file()
        {
            std::fs::remove_file(archive)?;
        }
        std::fs::remove_file(out.join(format!("{id}.json")))?;
    }
    Ok(())
}

/// Copy only the self-contained bundle, then recover it with no source access.
pub fn drill(target: &std::path::Path) -> Result<serde_json::Value> {
    let start = std::time::Instant::now();
    let config = crate::evac_auto::config::Config::load()?;
    let out = PathBuf::from(shellexpand::tilde(&config.bundle_dir()).as_ref());
    let current: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join("current.json"))?)?;
    let source = current["bundle"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("no staged bundle"))?;
    anyhow::ensure!(
        std::fs::metadata(source)?.len() <= 256 * 1024,
        "bundle too large"
    );
    let bytes = std::fs::read(source)?;
    // Validate before publishing anything into the requested fresh destination.
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(&bytes))?;
    let mut embedded = Vec::new();
    zip.by_name("bundle.json")?
        .take(65537)
        .read_to_end(&mut embedded)?;
    anyhow::ensure!(embedded.len() <= 65536, "manifest too large");
    let manifest: serde_json::Value = serde_json::from_slice(&embedded)?;
    verify_zip(&bytes, &manifest)?;
    std::fs::create_dir(target)?;
    let save = |name: &str, value: &[u8]| -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(target)?;
        file.write_all(value)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(target.join(name))?;
        Ok(())
    };
    save("bundle.zip", &bytes)?;
    save("bundle.json", &embedded)?;
    for item in manifest["items"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing items"))?
    {
        let project = item["project_key"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing project"))?;
        anyhow::ensure!(
            project
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
            "unsafe project key"
        );
        let mut value = Vec::new();
        zip.by_name(&format!("mvhs/{project}.json"))?
            .take(256 * 1024 + 1)
            .read_to_end(&mut value)?;
        save(&format!("{project}.json"), &value)?;
    }
    Ok(
        serde_json::json!({"verified":true,"projects":manifest["items"].as_array().map(Vec::len),"bundle_bytes":bytes.len(),"elapsed_ms":start.elapsed().as_millis(),"target":target,"source_files_read":false,"cloud":false}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_manifest_archive_mismatch() {
        let mut zip = ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("mvhs/test.json", FileOptions::<()>::default())
            .unwrap();
        zip.write_all(b"{}").unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let manifest = serde_json::json!({"schema":"hypomnema.bundle.v1","items":[{"project_key":"test","size_bytes":2,"mvh_hash":"wrong"}]});
        assert!(
            verify_zip(&bytes, &manifest)
                .unwrap_err()
                .to_string()
                .contains("integrity")
        );
    }
}
