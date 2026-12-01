//! Minimal viable handoff (MVH) record and its JSON Schema validation.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MvhState {
    InProgress,
    Blocked,
    Review,
    Paused,
    HandoffReady,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mvh {
    pub schema: String,
    pub project: String,
    pub worktree: String,
    pub branch: Option<String>,
    pub goal: String,
    pub state: MvhState,
    pub open_files: Vec<String>,
    pub decisions: Vec<String>,
    pub blockers: Vec<String>,
    pub next_action: String,
    pub verify: Vec<String>,
    pub refs: Vec<String>,
    pub last_verified_at: i64,
    pub dirty: bool,
    pub head_sha: Option<String>,
    pub hints_for_unknown_agent: Vec<String>,
    pub secrets_redacted: bool,
}

impl Mvh {
    pub fn schema_value() -> serde_json::Value {
        serde_json::from_str(include_str!("../../../schemas/mvh.schema.json")).unwrap()
    }
    pub fn validate(&self) -> anyhow::Result<()> {
        let compiled = jsonschema::JSONSchema::compile(&Self::schema_value())
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        if let Err(e) = compiled.validate(&serde_json::to_value(self)?) {
            let mut msg = String::new();
            for err in e {
                msg.push_str(&err.to_string());
                msg.push('\n');
            }
            anyhow::bail!("mvh validation failed: {}", msg);
        }
        Ok(())
    }
}
