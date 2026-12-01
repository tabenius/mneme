//! Bounded retention ("vacuum") for the local index.
//!
//! Pruning removes whole sessions, oldest first, either by age or until the
//! projected index size fits a target. It is modelled on `journalctl
//! --vacuum-time` / `--vacuum-size`: the bound is a policy, not a hard quota,
//! and whole records are removed rather than partially truncating one.
//!
//! Removing rows alone does not free disk space (and leaves text in free pages
//! and the WAL), so an applied prune runs the same physical cleanup as erasure.
//! It also discards the derived semantic model before deleting rows, because
//! that model was built from the pruned text.
//!
//! A per-source watermark records the newest session removed by retention. The
//! collector skips upstream sessions at or below it, so pruning is not undone
//! by the next backfill. A session that is updated upstream above the watermark
//! is collected again. `mneme prune --clear-retention` removes the watermark.

use crate::{collect, erase, now_ms, store::Store};
use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub use mneme_core::retention::{
    Policy, Row, Selection, filter_inventory, parse_age, parse_size, require_bound,
};

/// Report (and with `apply`, physically remove) sessions outside the policy.
/// Applying requires the collector lock, so a running collector is never raced.
pub fn prune(store: &Store, policy: &Policy, apply: bool, keep_semantic: bool) -> Result<Value> {
    anyhow::ensure!(
        store.path.is_file(),
        "index {} does not exist",
        store.path.display()
    );
    let _lock = if apply {
        Some(collect::lock(store).context("stop the collector before pruning")?)
    } else {
        None
    };
    prune_locked(store, policy, apply, keep_semantic)
}

/// Caller must hold the collector lock when `apply` is true (used by the
/// collector's own periodic enforcement).
pub fn prune_locked(
    store: &Store,
    policy: &Policy,
    apply: bool,
    keep_semantic: bool,
) -> Result<Value> {
    anyhow::ensure!(
        policy.older_than_ms.is_some() || policy.max_bytes.is_some(),
        "retention needs an age or size bound"
    );
    // A dry run must not open the index read-write (or create side files).
    // It also may scan the whole index, so avoid the interactive query deadline.
    let mut c = if apply {
        store.writer()?
    } else {
        store.maintenance_reader()?
    };
    let pending = erase::pending(&c)?;
    let index_bytes = file_bytes(&store.path);
    let rows = load_rows(&c, policy.source.as_deref())?;
    let selection = mneme_core::retention::select(rows, policy, index_bytes, now_ms());
    let selected_bytes = selection.estimated_bytes;
    let projected = index_bytes.saturating_sub(selected_bytes);
    let target_met = policy.max_bytes.is_none_or(|max| projected <= max);
    let semantic_dir = store
        .path
        .parent()
        .map(|p| p.join("semantic"))
        .filter(|dir| dir.join("manifest.json").is_file());
    let mut report = json!({
        "dry_run": !apply,
        "policy": {
            "older_than_ms": policy.older_than_ms,
            "max_bytes": policy.max_bytes,
            "source": policy.source,
        },
        "index_bytes": index_bytes,
        "candidates": {
            "sessions": selection.rows.len(),
            "hidden_sessions": selection.hidden_sessions,
            "estimated_bytes": selected_bytes,
        },
        "projected_index_bytes": projected,
        "target_bytes": policy.max_bytes,
        "target_met": target_met,
        "watermarks": selection.watermarks,
        "cleanup_pending": pending,
        "copies_not_reached": "Earlier snapshots and backups still contain pruned sessions; prune them separately.",
    });
    if let Some(first) = selection.rows.iter().map(|row| row.updated).min() {
        report["oldest_selected_updated_ms"] = json!(first);
    }
    if let Some(last) = selection.rows.iter().map(|row| row.updated).max() {
        report["newest_selected_updated_ms"] = json!(last);
    }
    if semantic_dir.is_some() && !selection.rows.is_empty() {
        report["semantic_model"] = json!(if keep_semantic {
            "kept (--keep-semantic): it still holds vocabulary and keys derived from pruned text; rebuild with mneme semantic-build"
        } else {
            "will be discarded: it is derived from pruned text; rebuild with mneme semantic-build"
        });
    }
    if !apply {
        return Ok(report);
    }
    if selection.rows.is_empty() {
        if !pending {
            return Ok(report);
        }
        // Finish an interrupted erasure/prune even though nothing new matched.
        erase::finish_cleanup(&c, &mut report)?;
        report["resumed_cleanup"] = json!(true);
        report["index_bytes_after"] = json!(file_bytes(&store.path));
        return Ok(report);
    }
    // Discard the derived model first: a failure aborts before rows are lost.
    if !keep_semantic && let Some(dir) = &semantic_dir {
        let removed = erase::discard_semantic(dir)?;
        report["semantic_model"] = json!({"discarded": removed, "rebuild": "mneme semantic-build"});
    }
    erase::mark_pending(&c)?;
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TEMP TABLE doomed(key TEXT PRIMARY KEY, source TEXT NOT NULL, id TEXT NOT NULL);",
    )?;
    {
        let mut insert = tx.prepare("INSERT INTO doomed VALUES(?1,?2,?3)")?;
        for row in &selection.rows {
            insert.execute(params![row.key, row.source, row.id])?;
        }
    }
    // Record the watermark in the same transaction as the deletes. Never lower
    // an existing watermark: that would silently re-download pruned history.
    for (source, before) in &selection.watermarks {
        tx.execute(
            "INSERT INTO meta(key,value) VALUES(?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=max(value,excluded.value)",
            params![format!("retention_before:{source}"), before],
        )?;
    }
    erase::delete_doomed(&tx)?;
    let remaining: i64 = tx.query_row(
        "SELECT count(*) FROM sessions WHERE key IN (SELECT key FROM doomed)",
        [],
        |r| r.get(0),
    )?;
    anyhow::ensure!(
        remaining == 0,
        "selected sessions remain after prune delete"
    );
    tx.execute_batch("DROP TABLE doomed;")?;
    tx.commit()?;
    report["pruned"] = report["candidates"].take();
    erase::finish_cleanup(&c, &mut report)?;
    let after = file_bytes(&store.path);
    report["index_bytes_after"] = json!(after);
    report["target_met_after"] = json!(policy.max_bytes.is_none_or(|max| after <= max));
    if !target_met {
        report["warning"] = json!(
            "The index still exceeds the size target because the remaining recent sessions do not fit. Age pruning or a larger target is required."
        );
    }
    Ok(report)
}

/// Remove retention watermarks so unchanged older sessions may be collected
/// again. This changes policy metadata only, never session data.
pub fn clear_retention(store: &Store, source: Option<&str>, apply: bool) -> Result<Value> {
    if !store.path.is_file() {
        return Ok(json!({"dry_run": !apply, "cleared": 0}));
    }
    if !apply {
        let c = store.maintenance_reader()?;
        let cleared = count_watermarks(&c, source)?;
        return Ok(json!({"dry_run": true, "cleared": cleared}));
    }
    let c = store.writer()?;
    let cleared = match source {
        Some(source) => c.execute(
            "DELETE FROM meta WHERE key=?1",
            [format!("retention_before:{source}")],
        )?,
        None => c.execute("DELETE FROM meta WHERE key LIKE 'retention_before:%'", [])?,
    };
    Ok(json!({"dry_run": false, "cleared": cleared}))
}

fn count_watermarks(c: &Connection, source: Option<&str>) -> Result<i64> {
    Ok(match source {
        Some(source) => c.query_row(
            "SELECT count(*) FROM meta WHERE key=?1",
            [format!("retention_before:{source}")],
            |r| r.get(0),
        )?,
        None => c.query_row(
            "SELECT count(*) FROM meta WHERE key LIKE 'retention_before:%'",
            [],
            |r| r.get(0),
        )?,
    })
}

fn load_rows(c: &Connection, source: Option<&str>) -> Result<Vec<Row>> {
    let mut stmt = c.prepare(
        "SELECT s.key,s.source,s.id,s.updated,s.deleted,
          length(cast(s.raw AS blob))
          + coalesce((SELECT sum(coalesce(length(cast(m.text AS blob)),0)+coalesce(length(cast(m.raw AS blob)),0)) FROM messages m WHERE m.session_key=s.key),0)
          + coalesce((SELECT sum(coalesce(length(cast(t.input AS blob)),0)+coalesce(length(cast(t.output AS blob)),0)+coalesce(length(cast(t.raw AS blob)),0)) FROM tool_runs t WHERE t.session_key=s.key),0)
          + coalesce((SELECT sum(coalesce(length(cast(e.raw AS blob)),0)) FROM events e WHERE e.source=s.source AND e.session_id=s.id),0)
         FROM sessions s WHERE (?1 IS NULL OR s.source=?1) ORDER BY s.updated,s.key",
    )?;
    let rows = stmt
        .query_map(params![source], |r| {
            Ok(Row {
                key: r.get(0)?,
                source: r.get(1)?,
                id: r.get(2)?,
                updated: r.get(3)?,
                deleted: r.get::<_, i64>(4)? != 0,
                bytes: r.get::<_, i64>(5)?.max(0) as u64,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn file_bytes(path: &Path) -> u64 {
    let wal = PathBuf::from(format!("{}-wal", path.display()));
    [path.to_path_buf(), wal]
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|meta| meta.len())
        .sum()
}
