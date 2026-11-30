//! Private operator settings, never bundle content or MCP output.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub dash_url: Option<String>,
    /// Path to a plain bearer token in an owner-only file, never the token itself.
    pub push_credential_file: Option<PathBuf>,
    pub bundle_dir: Option<String>,
    pub projects: Option<String>,
    #[serde(default)]
    pub roots: Vec<PathBuf>,
    #[serde(default)]
    pub handoffs: std::collections::BTreeMap<String, PathBuf>,
}

impl Config {
    pub fn validate_destination(value: &str) -> Result<reqwest::Url> {
        let url = reqwest::Url::parse(value).context("invalid Hypomnema destination")?;
        ensure!(
            url.as_str().trim_end_matches('/') == "https://dash.ragbaz.cc",
            "Hypomnema push destination must be https://dash.ragbaz.cc"
        );
        Ok(url)
    }
    pub fn path() -> PathBuf {
        if let Some(path) = std::env::var_os("HYPNOMEMA_CONFIG") {
            return PathBuf::from(path);
        }
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(shellexpand::tilde("~/.config").as_ref()));
        base.join("hypomnema/config.json")
    }

    pub fn load() -> Result<Self> {
        let path = Self::path();
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                ensure!(
                    std::env::var_os("HYPNOMEMA_CONFIG").is_none(),
                    "explicit Hypomnema config not found"
                );
                return Ok(Self::default());
            }
            Err(e) => return Err(e).context("inspect Hypomnema config"),
        };
        ensure!(
            metadata.file_type().is_file(),
            "Hypomnema config must be a regular file, not a symlink"
        );
        ensure!(metadata.len() <= 65536, "Hypomnema config too large");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                metadata.permissions().mode() & 0o077 == 0,
                "Hypomnema config must be private; chmod 600 the file"
            );
        }
        // Do not include parser errors: they can contain credential values.
        serde_json::from_slice(&std::fs::read(path).context("read Hypomnema config")?)
            .map_err(|_| anyhow::anyhow!("invalid Hypomnema config JSON or unknown setting"))
    }

    pub fn bundle_dir(&self) -> String {
        std::env::var("HYPNOMEMA_BUNDLE_DIR")
            .ok()
            .or_else(|| self.bundle_dir.clone())
            .unwrap_or_else(|| "~/.local/state/hypomnema".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_settings_and_rejects_unknown_fields() {
        let c: Config = serde_json::from_str(r#"{"dash_url":"https://example.com","push_credential_file":"/private/token","bundle_dir":"/test","projects":"one,two"}"#).unwrap();
        assert_eq!(
            c.push_credential_file.as_deref(),
            Some(std::path::Path::new("/private/token"))
        );
        assert!(serde_json::from_str::<Config>(r#"{"typo":true}"#).is_err());
    }
    #[test]
    fn credential_destination_is_pinned() {
        assert!(Config::validate_destination("https://dash.ragbaz.cc").is_ok());
        for url in [
            "http://dash.ragbaz.cc",
            "https://attacker.test",
            "https://dash.ragbaz.cc@attacker.test",
            "https://dash.ragbaz.cc/?x=1",
        ] {
            assert!(Config::validate_destination(url).is_err());
        }
    }
}
