use crate::evac_auto::{
    config::Config,
    types::{Mvh, MvhState},
};
use anyhow::{Context, Result, ensure};
use std::io::Read;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Command,
};
use wait_timeout::ChildExt;

#[derive(Debug)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head_sha: Option<String>,
    pub dirty: bool,
}

pub(crate) fn git(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut child = Command::new("git")
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
        .args(args)
        .current_dir(path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("run git metadata query")?;
    let stdout = child.stdout.take().context("git metadata pipe")?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(2 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let status = child.wait_timeout(std::time::Duration::from_secs(10))?;
    if status.is_none() {
        let _ = child.kill(); // This exact child only; never signal a process group.
        let _ = child.wait();
    }
    let bytes = reader
        .join()
        .map_err(|_| anyhow::anyhow!("git metadata reader failed"))??;
    ensure!(status.is_some(), "git metadata query timed out");
    ensure!(bytes.len() <= 2 * 1024 * 1024, "git metadata exceeds limit");
    ensure!(
        status.is_some_and(|s| s.success()),
        "git metadata query failed"
    );
    Ok(bytes)
}

/// Only configured repository roots (or cwd), never a host-wide crawl.
pub fn list_worktrees() -> Result<Vec<Worktree>> {
    let config = Config::load()?;
    let roots = if config.roots.is_empty() {
        vec![std::env::current_dir()?]
    } else {
        config.roots
    };
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    for root in roots {
        let root = PathBuf::from(shellexpand::tilde(&root.to_string_lossy()).as_ref());
        let output = git(&root, &["worktree", "list", "--porcelain", "-z"])?;
        let mut path = None;
        let mut branch = None;
        let mut sha = None;
        for field in output.split(|b| *b == 0) {
            let field = std::str::from_utf8(field).context("non-UTF8 worktree metadata")?;
            if let Some(value) = field.strip_prefix("worktree ") {
                path = Some(PathBuf::from(value));
            } else if let Some(value) = field.strip_prefix("HEAD ") {
                sha = Some(value.to_owned());
            } else if let Some(value) = field.strip_prefix("branch refs/heads/") {
                branch = Some(value.to_owned());
            } else if field.is_empty()
                && let Some(path) = path.take()
            {
                let path = std::fs::canonicalize(path)?;
                if seen.insert(path.clone()) {
                    let dirty = !changed_files(&path)?.is_empty();
                    result.push(Worktree {
                        path,
                        branch: branch.take(),
                        head_sha: sha.take(),
                        dirty,
                    });
                }
            }
        }
    }
    ensure!(
        !result.is_empty() && result.len() <= 128,
        "expected 1..128 worktrees"
    );
    Ok(result)
}

pub(crate) fn changed_files(path: &Path) -> Result<Vec<String>> {
    let mut names = BTreeSet::new();
    for args in [
        vec!["diff", "--no-ext-diff", "--name-only", "-z"],
        vec!["diff", "--no-ext-diff", "--cached", "--name-only", "-z"],
        vec!["ls-files", "--others", "--exclude-standard", "-z"],
    ] {
        for name in git(path, &args)?
            .split(|b| *b == 0)
            .filter(|v| !v.is_empty())
        {
            names.insert(
                std::str::from_utf8(name)
                    .context("non-UTF8 changed path")?
                    .to_owned(),
            );
        }
    }
    ensure!(
        names.len() <= 200,
        "too many changed files; explicit handoff required"
    );
    Ok(names.into_iter().collect())
}

pub fn scan_project(wt: &Worktree) -> Result<Mvh> {
    let project = wt
        .path
        .file_name()
        .and_then(|p| p.to_str())
        .context("worktree needs a project name")?
        .to_owned();
    let config = Config::load()?;
    let mut mvh = if let Some(input) = config.handoffs.get(&project) {
        let path = PathBuf::from(shellexpand::tilde(&input.to_string_lossy()).as_ref());
        ensure!(
            std::fs::symlink_metadata(&path)?.file_type().is_file(),
            "handoff input must be a regular file"
        );
        ensure!(
            std::fs::metadata(&path)?.len() <= 256 * 1024,
            "handoff input exceeds limit"
        );
        let value: Mvh = serde_json::from_slice(&std::fs::read(&path)?)
            .map_err(|_| anyhow::anyhow!("invalid reviewed handoff JSON"))?;
        ensure!(
            value.project == project,
            "reviewed handoff project mismatch"
        );
        value.validate()?;
        ensure!(
            !crate::evac_draft::is_draft(&value.blockers),
            "configured handoff is an unreviewed draft; review it and delete its UNREVIEWED DRAFT blocker"
        );
        value
    } else {
        Mvh {
            schema: "hypomnema.mvh.v1".into(),
            project: project.clone(),
            worktree: String::new(),
            branch: None,
            goal: "Unknown: no reviewed handoff configured".into(),
            state: MvhState::Paused,
            open_files: vec![],
            decisions: vec![],
            blockers: vec!["Project intent and next action need a reviewed handoff".into()],
            next_action: "Read local project instructions and confirm the goal with the operator"
                .into(),
            verify: vec![],
            refs: vec![],
            last_verified_at: 0,
            dirty: false,
            head_sha: None,
            hints_for_unknown_agent: vec![],
            secrets_redacted: false,
        }
    };
    // Observations do not establish the truth of the handoff's intent or tests.
    mvh.worktree = wt.path.to_string_lossy().into_owned();
    mvh.branch = wt.branch.clone();
    mvh.head_sha = wt.head_sha.clone();
    mvh.dirty = wt.dirty;
    mvh.open_files = changed_files(&wt.path)?;
    mvh.hints_for_unknown_agent.push("Capture includes Git metadata and changed path names only, not uncommitted file contents. Map this project's root to its relocated checkout; do not execute historical commands without review.".into());
    Ok(mvh)
}
