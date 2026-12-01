//! Retention policy and selection ("vacuum"), independent of storage.
use anyhow::{Result, bail};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Default)]
pub struct Policy {
    /// Remove sessions last updated before `now - older_than_ms`.
    pub older_than_ms: Option<i64>,
    /// Keep pruning oldest sessions until the projected index size fits.
    pub max_bytes: Option<u64>,
    /// Restrict the policy to one source instance.
    pub source: Option<String>,
}

pub struct Row {
    pub key: String,
    pub source: String,
    pub id: String,
    pub updated: i64,
    pub deleted: bool,
    pub bytes: u64,
}

pub struct Selection {
    pub rows: Vec<Row>,
    pub hidden_sessions: usize,
    pub estimated_bytes: u64,
    pub watermarks: BTreeMap<String, i64>,
}

/// Drop inventory entries that retention already removed upstream-side.
pub fn filter_inventory(sessions: &mut Vec<Value>, before: i64) {
    sessions.retain(|session| {
        session
            .pointer("/time/updated")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            > before
    });
}

/// Choose sessions outside the policy: hidden ones always, then the oldest
/// visible groups by age or until the projected size fits. `now_ms` is
/// passed in so hosts without a clock (browser wasm) can call this.
pub fn select(rows: Vec<Row>, policy: &Policy, index_bytes: u64, now_ms: i64) -> Selection {
    let cutoff = policy.older_than_ms.map(|age| now_ms.saturating_sub(age));
    let mut selected = HashSet::new();
    let mut hidden_sessions = 0;
    // Sessions already hidden because upstream removed them are always eligible.
    for row in &rows {
        if row.deleted {
            selected.insert(row.key.clone());
            hidden_sessions += 1;
        }
    }
    let hidden_bytes: u64 = rows
        .iter()
        .filter(|row| row.deleted)
        .map(|row| row.bytes)
        .sum();
    let mut visible: Vec<&Row> = rows.iter().filter(|row| !row.deleted).collect();
    visible.sort_by(|a, b| (a.updated, a.key.as_str()).cmp(&(b.updated, b.key.as_str())));
    let mut projected = index_bytes.saturating_sub(hidden_bytes);
    let mut watermarks = BTreeMap::new();
    let mut start = 0;
    while start < visible.len() {
        let updated = visible[start].updated;
        let mut end = start;
        let mut group_bytes = 0u64;
        while end < visible.len() && visible[end].updated == updated {
            group_bytes = group_bytes.saturating_add(visible[end].bytes);
            end += 1;
        }
        // Group by updated timestamp: a size-based cut must not split a group,
        // otherwise the watermark would skip a session that was not pruned.
        let by_age = cutoff.is_some_and(|cutoff| updated < cutoff);
        let by_size = policy.max_bytes.is_some_and(|max| projected > max);
        if !(by_age || by_size) {
            break;
        }
        for row in &visible[start..end] {
            selected.insert(row.key.clone());
            let watermark = watermarks.entry(row.source.clone()).or_insert(updated);
            *watermark = (*watermark).max(updated);
        }
        projected = projected.saturating_sub(group_bytes);
        start = end;
    }
    let selected_rows: Vec<Row> = rows
        .into_iter()
        .filter(|row| selected.contains(&row.key))
        .collect();
    let estimated_bytes = selected_rows.iter().map(|row| row.bytes).sum();
    Selection {
        rows: selected_rows,
        hidden_sessions,
        estimated_bytes,
        watermarks,
    }
}

/// Accept journalctl-style spans such as `30d`, `1w`, `12h`, `90m` or `45s`.
pub fn parse_age(text: &str) -> std::result::Result<i64, String> {
    let value = text.trim();
    let split = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    let (digits, unit) = value.split_at(split);
    let count: i64 = digits
        .parse()
        .map_err(|_| format!("invalid duration {text:?}; use e.g. 30d, 1w or 12h"))?;
    let factor = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "s" => 1_000,
        "m" | "min" => 60 * 1_000,
        "h" => 60 * 60 * 1_000,
        "d" => 24 * 60 * 60 * 1_000,
        "w" => 7 * 24 * 60 * 60 * 1_000,
        "mo" | "month" => 30 * 24 * 60 * 60 * 1_000,
        "y" => 365 * 24 * 60 * 60 * 1_000,
        _ => return Err(format!("unknown duration unit in {text:?}")),
    };
    count
        .checked_mul(factor)
        .filter(|value| *value > 0)
        .ok_or_else(|| format!("duration {text:?} is out of range"))
}

/// Accept `1G`, `1GiB`, `500M`, `2T` or a plain byte count (binary units).
pub fn parse_size(text: &str) -> std::result::Result<u64, String> {
    let value = text.trim().to_ascii_lowercase();
    let split = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    let (digits, unit) = value.split_at(split);
    let count: u64 = digits
        .parse()
        .map_err(|_| format!("invalid size {text:?}; use e.g. 1G, 500M or 1048576"))?;
    let factor = match unit.trim() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        "t" | "tb" | "tib" => 1024 * 1024 * 1024 * 1024,
        _ => return Err(format!("unknown size unit in {text:?}")),
    };
    count
        .checked_mul(factor)
        .ok_or_else(|| format!("size {text:?} is out of range"))
}

/// Reject a policy that cannot do anything (used by the CLI).
pub fn require_bound(policy: &Policy) -> Result<()> {
    if policy.older_than_ms.is_none() && policy.max_bytes.is_none() {
        bail!("retention requires --older-than or --max-size");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{parse_age, parse_size};

    #[test]
    fn parses_journalctl_style_durations_and_sizes() {
        assert_eq!(parse_age("30d"), Ok(30 * 86_400_000));
        assert_eq!(parse_age("1w"), Ok(7 * 86_400_000));
        assert_eq!(parse_age("90m"), Ok(90 * 60_000));
        assert_eq!(parse_age("45"), Ok(45_000));
        assert!(parse_age("0d").is_err());
        assert!(parse_age("3fortnights").is_err());
        assert_eq!(parse_size("1G"), Ok(1024 * 1024 * 1024));
        assert_eq!(parse_size("1GiB"), Ok(1024 * 1024 * 1024));
        assert_eq!(parse_size("500M"), Ok(500 * 1024 * 1024));
        assert_eq!(parse_size("1024"), Ok(1024));
        assert!(parse_size("many").is_err());
    }

    #[test]
    fn selection_uses_the_given_clock_and_never_splits_a_timestamp_group() {
        use super::{Policy, Row, select};
        let row = |key: &str, updated: i64, deleted: bool| Row {
            key: key.into(),
            source: "s".into(),
            id: key.into(),
            updated,
            deleted,
            bytes: 10,
        };
        let rows = vec![
            row("hidden", 5_000, true),
            row("a", 1_000, false),
            row("b", 1_000, false),
            row("c", 9_000, false),
        ];
        let policy = Policy {
            older_than_ms: Some(5_000),
            ..Policy::default()
        };
        let chosen = select(rows, &policy, 40, 10_000);
        let mut keys: Vec<_> = chosen.rows.iter().map(|r| r.key.as_str()).collect();
        keys.sort();
        assert_eq!(keys, ["a", "b", "hidden"]);
        assert_eq!(chosen.hidden_sessions, 1);
        assert_eq!(chosen.watermarks["s"], 1_000);
        // Size bound: the 1_000 group goes whole even though one row would fit.
        let rows = vec![
            row("a", 1_000, false),
            row("b", 1_000, false),
            row("c", 9_000, false),
        ];
        let policy = Policy {
            max_bytes: Some(25),
            ..Policy::default()
        };
        assert_eq!(select(rows, &policy, 30, 10_000).rows.len(), 2);
    }
}
