//! The read-only query model shared by the CLI, the MCP tools and any host.
use anyhow::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Default, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Query {
    /// Only opencode is supported in the foundation release.
    pub harness: Option<String>,
    /// Named source instance; never conflates identical session IDs on different sources.
    pub source: Option<String>,
    pub session_id: Option<String>,
    /// Restrict retrieval to one source message; combine with text_offset for long messages.
    pub message_id: Option<String>,
    /// Character offset into message text (default 0).
    pub text_offset: Option<u32>,
    /// Characters per message excerpt: default 2000, maximum 16000.
    pub text_limit: Option<u32>,
    /// Exact project directory, not a path to read.
    pub directory: Option<String>,
    pub project_id: Option<String>,
    pub role: Option<String>,
    pub model: Option<String>,
    pub agent: Option<String>,
    pub tool: Option<String>,
    /// Restrict tool runs to one call; combine with text_offset to page long input/output.
    pub tool_call_id: Option<String>,
    pub status: Option<String>,
    /// Literal text, an FTS5 expression in fts mode, or natural-language ranked query.
    pub query: Option<String>,
    /// literal (default), fts, ranked_fts (OR/BM25), concept, semantic (local LSA), or hybrid.
    pub mode: Option<String>,
    /// Inclusive UTC Unix milliseconds. Applies to creation time except session listings (updated time).
    pub since_ms: Option<i64>,
    /// Exclusive UTC Unix milliseconds.
    pub until_ms: Option<i64>,
    pub include_children: Option<bool>,
    /// updated_desc (session default), created_desc, or created_asc.
    pub sort: Option<String>,
    /// Default 20, maximum 100.
    pub limit: Option<u32>,
    /// Opaque continuation from the same tool/filters; expires when index generation changes.
    pub cursor: Option<String>,
    /// Required for aggregate: project, model, agent, role, tool, status, or day.
    pub group_by: Option<String>,
    /// Ranked search temporal interval: today, yesterday, last_week, this_week, past_7_days, past_30_days.
    pub time_frame: Option<String>,
    /// Freeze personal temporal interpretation at UTC Unix milliseconds; defaults to now.
    pub as_of_ms: Option<i64>,
    /// Entity ID or exact alias for semantic search / knowledge lookup.
    pub entity: Option<String>,
    /// For knowledge assertions, e.g. priority, preference or flagship.
    pub predicate: Option<String>,
    pub asserted_by: Option<String>,
    /// Include inferred assertions; false by default.
    pub include_inferred: Option<bool>,
    /// history_get_context: messages on each side of message_id, 1..10 (default 3).
    pub window: Option<u32>,
}

/// Bounds every host enforces before touching an index.
pub fn validate(q: &Query) -> Result<()> {
    anyhow::ensure!(
        q.text_limit.is_none_or(|n| (1..=16000).contains(&n)),
        "text_limit must be 1..16000"
    );
    anyhow::ensure!(
        q.limit.is_none_or(|n| (1..=100).contains(&n)),
        "limit must be 1..100"
    );
    anyhow::ensure!(
        q.harness.as_deref().is_none_or(|h| h == "opencode"),
        "Only harness=opencode is indexed; no cross-harness fallback"
    );
    anyhow::ensure!(
        q.mode.as_deref().is_none_or(|m| matches!(
            m,
            "literal" | "fts" | "ranked_fts" | "concept" | "semantic" | "hybrid"
        )),
        "mode must be literal, fts, ranked_fts, concept, semantic or hybrid"
    );
    anyhow::ensure!(
        q.sort
            .as_deref()
            .is_none_or(|s| matches!(s, "updated_desc" | "created_desc" | "created_asc")),
        "Unsupported sort"
    );
    if let (Some(a), Some(b)) = (q.since_ms, q.until_ms) {
        anyhow::ensure!(a < b, "since_ms must precede until_ms");
    }
    if let Some(text) = &q.query {
        anyhow::ensure!(
            !text.trim().is_empty() && text.len() <= 4096,
            "query must contain 1..4096 bytes"
        );
    }
    if let Some(cursor) = &q.cursor {
        anyhow::ensure!(cursor.len() <= 4096, "cursor too long");
    }
    Ok(())
}

/// Stable record key: SHA-256 of the JSON array of identity parts.
pub fn key(parts: &[&str]) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(parts).expect("strings serialize"))
    )
}
