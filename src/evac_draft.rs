//! Draft a Hypomnema handoff from local evidence, for a person to review.
//!
//! A draft is never a handoff. Its first blocker is [`DRAFT_MARKER`], and
//! `evac build` and `evac-auto` refuse any input that still carries it, so a
//! draft cannot be bundled or pushed until someone has read it and removed
//! the line. Session history is quoted only as titles and evidence references
//! (scrubbed of secrets); nothing a session said becomes a goal, decision,
//! command or next action, because recorded text is evidence, not instructions.
use crate::{
    evac::{Handoff, valid_project, validate},
    evac_auto::scanner::{changed_files, git},
    store::{Query, Store},
};
use anyhow::{Context, Result, ensure};
use mneme_core::secrets::strip_secrets;
use serde_json::Value;
use std::{io::Write, path::Path};

pub const DRAFT_MARKER: &str = "UNREVIEWED DRAFT: check every field against the repository and the sessions in refs, then delete this line.";
const MAX_SESSIONS: u32 = 10;

/// True if a handoff still carries the draft marker.
pub fn is_draft(blockers: &[String]) -> bool {
    blockers.iter().any(|b| b == DRAFT_MARKER)
}

fn project_key(worktree: &Path) -> Result<String> {
    let name = worktree
        .file_name()
        .and_then(|n| n.to_str())
        .context("worktree needs a directory name")?;
    let mut key: String = name
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    key = key
        .trim_start_matches(['-', '_'])
        .chars()
        .take(64)
        .collect();
    ensure!(
        valid_project(&key),
        "cannot derive a project key from {name:?}; rename the directory or write the handoff by hand"
    );
    Ok(key)
}

fn line(bytes: Vec<u8>) -> Option<String> {
    let text = String::from_utf8(bytes).ok()?.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn quoted(text: &str, max: usize) -> String {
    let (clean, _) = strip_secrets(text);
    let one_line: String = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    one_line.chars().take(max).collect()
}

fn iso(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant), UTC.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Build a draft for `worktree`. `store` is optional: without an index the
/// draft has Git metadata only.
pub fn draft(worktree: &Path, store: Option<&Store>, sessions: u32) -> Result<Handoff> {
    ensure!(
        (1..=MAX_SESSIONS).contains(&sessions),
        "sessions must be 1..{MAX_SESSIONS}"
    );
    let worktree = std::fs::canonicalize(worktree).context("worktree must exist")?;
    ensure!(worktree.is_dir(), "worktree must be a directory");
    line(git(&worktree, &["rev-parse", "--show-toplevel"])?).context("not a git worktree")?;
    let project = project_key(&worktree)?;
    let branch = line(git(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"])?);
    let head = line(git(&worktree, &["rev-parse", "--short=12", "HEAD"])?);
    let open_files = changed_files(&worktree)?;
    let directory = worktree.to_string_lossy().into_owned();

    let mut found: Vec<Value> = Vec::new();
    if let Some(store) = store {
        let q = Query {
            directory: Some(directory.clone()),
            limit: Some(sessions),
            ..Default::default()
        };
        let listed = store
            .query("history_list_sessions", &q)
            .context("read the history index")?;
        found = listed["items"].as_array().cloned().unwrap_or_default();
    }

    let mut refs = Vec::new();
    if let (Some(b), Some(h)) = (&branch, &head) {
        refs.push(format!("git: {b} @ {h}"));
    }
    for s in &found {
        let title = quoted(s["title"].as_str().unwrap_or("(untitled)"), 160);
        refs.push(format!(
            "{} session {} \"{}\" updated {} ({} messages)",
            s["evidence_ref"].as_str().unwrap_or("mneme:?"),
            quoted(s["session_id"].as_str().unwrap_or("?"), 64),
            title,
            s["updated_ms"]
                .as_i64()
                .map(iso)
                .unwrap_or_else(|| "unknown".into()),
            s["messages"].as_i64().unwrap_or(0),
        ));
    }
    let goal = match found.first().and_then(|s| s["title"].as_str()) {
        Some(title) => format!(
            "Draft, from the latest session title: {}",
            quoted(title, 400)
        ),
        None => "Unknown: no indexed session for this worktree; confirm the goal with the operator"
            .into(),
    };
    let mut decisions = Vec::new();
    if !open_files.is_empty() {
        decisions.push(format!(
            "{} uncommitted path(s) at draft time; their intent is not recorded",
            open_files.len()
        ));
    }
    let handoff = Handoff {
        project,
        worktree: directory,
        goal,
        state: "paused".into(),
        open_files,
        decisions,
        blockers: vec![DRAFT_MARKER.into()],
        next_action: "Review this draft against the repository and the listed sessions, then write the real next step".into(),
        verify: vec![],
        refs,
        // Nothing has been verified: a draft only records what was observed.
        last_verified_at: 0,
    };
    validate(&handoff).context("draft failed handoff validation")?;
    Ok(handoff)
}

/// Write a draft to a new file (never overwrites), owner-only.
pub fn write_new(path: &Path, handoff: &Handoff) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(path)
        .with_context(|| format!("create {} (it must not exist)", path.display()))?;
    file.write_all(&serde_json::to_vec_pretty(handoff)?)?;
    file.write_all(b"\n")?;
    Ok(())
}
