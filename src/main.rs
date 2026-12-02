use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use ragbaz_mneme::{
    api::Api,
    archive, collect, erase, evac, evac_auto,
    mcp::History,
    retain,
    store::{Query, Store, default_db},
};
use rmcp::ServiceExt;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    version,
    about = "Mneme: local evidence-oriented session history index"
)]
struct Args {
    #[arg(long, env = "MNEME_DB", global = true)]
    db: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Produce a local evacuation bundle from explicit handoff JSON files only.
    Evac {
        #[command(subcommand)]
        command: EvacCommand,
    },
    /// Verify the installed API and backfill once, or collect continuously with --follow.
    Collect {
        #[arg(long, env = "MNEME_URL")]
        url: String,
        #[arg(long, env = "MNEME_PASSWORD_FILE")]
        password_file: PathBuf,
        #[arg(long, default_value = "local-opencode")]
        source: String,
        #[arg(long)]
        follow: bool,
        #[arg(long, default_value_t = 15)]
        interval: u64,
        /// Permit an empty upstream session inventory (hides all indexed sessions).
        #[arg(long)]
        allow_empty_inventory: bool,
        /// Remove sessions older than this after each pass (e.g. 30d, 1w, 12h).
        #[arg(long, env = "MNEME_RETAIN_TIME", value_parser = retain::parse_age)]
        retain_time: Option<i64>,
        /// Keep the index near this size by pruning the oldest sessions (e.g. 1G).
        #[arg(long, env = "MNEME_MAX_SIZE", value_parser = retain::parse_size)]
        max_size: Option<u64>,
    },
    /// Run the stdio MCP server. Pass --admin to enable local administration.
    Mcp {
        #[arg(long)]
        admin: bool,
    },
    /// Change local settings. The only way to turn Nostoi receipts off:
    /// MCP clients may enable them but never disable them.
    Settings {
        #[arg(long, value_parser = ["on", "off"])]
        nostoi: Option<String>,
        #[arg(long, value_parser = ["on", "off"])]
        profiling: Option<String>,
    },
    /// Run one of the MCP queries locally; args is JSON, not SQL.
    Query {
        tool: String,
        #[arg(long, default_value = "{}")]
        args: String,
    },
    Status,
    /// Physically remove sessions the upstream source deleted (hidden today).
    /// Dry-run unless --apply; requires the collector to be stopped.
    Erase {
        /// Erase every upstream-removed (hidden) session.
        #[arg(long, required = true)]
        hidden: bool,
        #[arg(long)]
        apply: bool,
        /// Keep the semantic model even though it derives from erased text.
        #[arg(long)]
        keep_semantic: bool,
    },
    /// Bound index space by removing whole sessions, oldest first. Dry-run
    /// unless --apply; requires the collector to be stopped.
    Prune {
        /// Remove sessions last updated before now minus this span (e.g. 30d, 1w).
        #[arg(long, value_parser = retain::parse_age)]
        older_than: Option<i64>,
        /// Keep pruning the oldest sessions until the index fits this size (e.g. 1G).
        #[arg(long, value_parser = retain::parse_size)]
        max_size: Option<u64>,
        /// Restrict the policy to one source instance.
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        apply: bool,
        /// Keep the semantic model even though it derives from pruned text.
        #[arg(long)]
        keep_semantic: bool,
        /// Remove retention watermarks so older sessions may be collected again.
        #[arg(long)]
        clear_retention: bool,
    },
    /// Consistent owner-produced index export, validation and restore.
    Snapshot {
        #[command(subcommand)]
        command: SnapshotCommand,
    },
    /// Build a private local TF-IDF/LSA snapshot; no network or model download.
    SemanticBuild {
        #[arg(long, default_value_t = 128)]
        dimensions: u32,
    },
    /// Auto-generate hypomnema evacuation bundle by scanning worktrees
    EvacAuto {
        #[command(subcommand)]
        command: EvacAutoCommand,
    },
}

#[derive(Subcommand)]
enum EvacAutoCommand {
    /// Verify and recover the pre-staged bundle into a new directory, offline.
    Drill {
        #[arg(long)]
        target: PathBuf,
    },
    /// Build zip bundle from all git worktrees
    Build {
        #[arg(long)]
        projects: Option<String>,
        #[arg(long, env = "HYPNOMEMA_BUNDLE_DIR")]
        out: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Push latest staged ZIP bundle to Dash; credential is always a private file.
    Push {
        #[arg(long)]
        bundle: Option<String>,
        #[arg(long)]
        manifest: Option<String>,
        #[arg(long)]
        dash_url: Option<String>,
        /// Path to a plain bearer token, never the token itself.
        #[arg(long)]
        credential_file: Option<PathBuf>,
    },
    /// Show status
    Status,
}

#[derive(Subcommand)]
enum SnapshotCommand {
    /// Write a verified, self-contained copy of the index (VACUUM INTO). Never overwrites.
    Create {
        #[arg(long)]
        out: PathBuf,
        /// Seal it to this X25519 public key (base64url); no plaintext is published.
        #[arg(long)]
        seal_to: Option<String>,
    },
    /// Make an identity (private key) file for sealed snapshots and print its public key.
    Keygen {
        #[arg(long)]
        out: PathBuf,
    },
    /// Decrypt a sealed snapshot to a new plaintext snapshot file, then verify it.
    Open {
        #[arg(long)]
        from: PathBuf,
        #[arg(long)]
        identity_file: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Prove recovery: decrypt, restore into scratch, check counts and a query, clean up.
    Drill {
        #[arg(long)]
        from: PathBuf,
        #[arg(long)]
        identity_file: PathBuf,
    },
    /// Check integrity, schema and digest of a snapshot file; read-only.
    Verify {
        path: PathBuf,
        /// Expected lowercase hex SHA-256 of the whole file.
        #[arg(long)]
        sha256: Option<String>,
    },
    /// Install a verified snapshot as --db. Refuses an existing index.
    Restore {
        #[arg(long)]
        from: PathBuf,
        #[arg(long)]
        sha256: Option<String>,
        /// `from` is sealed: decrypt it with this identity first.
        #[arg(long)]
        identity_file: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum EvacCommand {
    /// Read-only verification of a reviewed gzip bundle; no network or credentials.
    Verify {
        #[arg(long)]
        bundle: PathBuf,
    },
    /// Explicitly upload a reviewed bundle; credentials are never discovered.
    Push {
        #[arg(long)]
        bundle: PathBuf,
        /// File containing a plain bearer token, not JSON.
        #[arg(long)]
        credential_file: PathBuf,
        #[arg(long, default_value = evac::PUSH_ENDPOINT)]
        endpoint: String,
    },
    /// Draft a handoff for one worktree from Git metadata and indexed session
    /// titles, for a person to review. Writes a new file; never bundles or pushes.
    Draft {
        #[arg(long)]
        worktree: PathBuf,
        #[arg(long)]
        out: PathBuf,
        /// Most recent sessions for this worktree to cite (1..10).
        #[arg(long, default_value_t = 5)]
        sessions: u32,
        /// Draft from Git metadata only, without reading the history index.
        #[arg(long)]
        no_history: bool,
    },
    /// Validate and bundle handoffs; no session scanning, network, or overwrite.
    Build {
        #[arg(long, required = true, num_args = 1..)]
        input: Vec<PathBuf>,
        #[arg(long)]
        output: PathBuf,
        /// Caller-selected observation time, in Unix seconds (not verification).
        #[arg(long)]
        observed_at: u64,
        #[arg(long, default_value = "evac")]
        name: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let store = Store::new(args.db.unwrap_or_else(default_db));
    match args.command {
        Command::Evac {
            command: EvacCommand::Verify { bundle },
        } => {
            let summary = evac::verify(&bundle)?;
            println!("{}", serde_json::to_string(&summary)?);
        }
        Command::Evac {
            command:
                EvacCommand::Push {
                    bundle,
                    credential_file,
                    endpoint,
                },
        } => {
            let summary = evac::push(&bundle, &credential_file, &endpoint).await?;
            println!("{}", serde_json::to_string(&summary)?);
        }
        Command::Evac {
            command:
                EvacCommand::Draft {
                    worktree,
                    out,
                    sessions,
                    no_history,
                },
        } => {
            let handoff = ragbaz_mneme::evac_draft::draft(
                &worktree,
                (!no_history).then_some(&store),
                sessions,
            )?;
            ragbaz_mneme::evac_draft::write_new(&out, &handoff)?;
            // Metadata only: the draft's text stays in the file.
            eprintln!(
                "draft {}: {} session reference(s), {} changed path(s). Review it, delete the UNREVIEWED DRAFT blocker, then `mneme evac build`.",
                out.display(),
                handoff
                    .refs
                    .iter()
                    .filter(|r| r.starts_with("mneme:"))
                    .count(),
                handoff.open_files.len()
            );
        }
        Command::Evac {
            command:
                EvacCommand::Build {
                    input,
                    output,
                    observed_at,
                    name,
                },
        } => {
            let summary = evac::build(&input, &output, &name, observed_at)?;
            println!("{}", serde_json::to_string(&summary)?);
        }
        Command::Erase {
            hidden: _,
            apply,
            keep_semantic,
        } => {
            println!(
                "{}",
                serde_json::to_string(&erase::hidden(&store, apply, keep_semantic)?)?
            );
        }
        Command::Prune {
            older_than,
            max_size,
            source,
            apply,
            keep_semantic,
            clear_retention,
        } => {
            let policy = retain::Policy {
                older_than_ms: older_than,
                max_bytes: max_size,
                source: source.clone(),
            };
            let value = if clear_retention {
                anyhow::ensure!(
                    older_than.is_none() && max_size.is_none(),
                    "--clear-retention cannot be combined with --older-than or --max-size"
                );
                retain::clear_retention(&store, source.as_deref(), apply)?
            } else {
                retain::require_bound(&policy)?;
                retain::prune(&store, &policy, apply, keep_semantic)?
            };
            println!("{}", serde_json::to_string(&value)?);
        }
        Command::Snapshot { command } => {
            let value = match command {
                SnapshotCommand::Create { out, seal_to: None } => archive::create(&store, &out)?,
                SnapshotCommand::Create {
                    out,
                    seal_to: Some(recipient),
                } => {
                    // The plaintext exists only as an owner-only scratch file
                    // beside the target and is removed whatever happens.
                    let scratch = out.with_extension("plain-partial");
                    let result = archive::create(&store, &scratch).and_then(|manifest| {
                        ragbaz_mneme::sealed::seal(&scratch, &manifest, &recipient, &out)
                    });
                    let _ = std::fs::remove_file(&scratch);
                    if result.is_err() {
                        let _ = std::fs::remove_file(&out);
                    }
                    result?
                }
                SnapshotCommand::Keygen { out } => ragbaz_mneme::sealed::keygen(&out)?,
                SnapshotCommand::Open {
                    from,
                    identity_file,
                    out,
                } => ragbaz_mneme::sealed::open(&from, &identity_file, &out)?,
                SnapshotCommand::Drill {
                    from,
                    identity_file,
                } => ragbaz_mneme::sealed::drill(&from, &identity_file)?,
                SnapshotCommand::Verify { path, sha256 } => {
                    archive::verify(&path, sha256.as_deref())?
                }
                SnapshotCommand::Restore {
                    from,
                    sha256,
                    identity_file: None,
                } => archive::restore(&from, &store, sha256.as_deref())?,
                SnapshotCommand::Restore {
                    from,
                    sha256,
                    identity_file: Some(identity),
                } => {
                    // `--sha256` names the sealed file here; the plaintext is
                    // checked against the digest sealed inside it.
                    if let Some(expected) = sha256.as_deref() {
                        let (actual, _) = archive::sha256_file(&from)?;
                        anyhow::ensure!(actual == expected, "sealed file digest mismatch");
                    }
                    let scratch = tempfile::Builder::new().prefix("mneme-open-").tempdir()?;
                    let plain = scratch.path().join("snapshot.sqlite");
                    ragbaz_mneme::sealed::open(&from, &identity, &plain)?;
                    archive::restore(&plain, &store, None)?
                }
            };
            println!("{}", serde_json::to_string(&value)?);
        }
        Command::Collect {
            url,
            password_file,
            source,
            follow,
            interval,
            allow_empty_inventory,
            retain_time,
            max_size,
        } => {
            anyhow::ensure!(
                !source.is_empty() && source.len() <= 128,
                "source must contain 1..128 bytes"
            );
            let retention = (retain_time.is_some() || max_size.is_some()).then(|| retain::Policy {
                older_than_ms: retain_time,
                max_bytes: max_size,
                source: Some(source.clone()),
            });
            let api = Api::new(&url, &password_file)?;
            if follow {
                collect::run(
                    api,
                    store,
                    source,
                    interval,
                    allow_empty_inventory,
                    retention,
                )
                .await?;
            } else {
                store.init()?;
                let _lock = collect::lock(&store)?;
                let info = api.verify().await?;
                store.source(&source, info["version"].as_str().unwrap_or("unknown"))?;
                collect::once(&api, &store, &source, true, allow_empty_inventory).await?;
                if let Some(policy) = &retention {
                    eprintln!(
                        "{}",
                        serde_json::to_string(&retain::prune_locked(&store, policy, true, false)?)?
                    );
                }
                println!(
                    "{}",
                    store.query("history_index_status", &Query::default())?
                );
            }
        }
        Command::Mcp { admin } => {
            // Discovery must work even while the collector is unavailable or
            // creating its first index. Each call opens the index afresh and
            // reports errors without terminating the MCP transport.
            let service = History { store, admin }
                .serve(rmcp::transport::stdio())
                .await?;
            service.waiting().await?;
        }
        Command::Query { tool, args } => {
            anyhow::ensure!(
                [
                    "history_list_sessions",
                    "history_search",
                    "history_get_session",
                    "history_get_messages",
                    "history_get_context",
                    "history_get_activity",
                    "history_get_tool_runs",
                    "history_aggregate",
                    "history_index_status",
                    "history_explain_query",
                    "history_get_knowledge"
                ]
                .contains(&tool.as_str()),
                "Unknown history tool"
            );
            let q: Query = serde_json::from_str(&args).context("Invalid query JSON")?;
            println!("{}", store.query(&tool, &q)?);
        }
        Command::Settings { nostoi, profiling } => {
            let on = |v: Option<String>| v.map(|v| v == "on");
            let patch = ragbaz_mneme::instance::SettingsPatch {
                nostoi: on(nostoi),
                profiling: on(profiling),
            };
            println!(
                "{}",
                ragbaz_mneme::instance::update_as(
                    &store,
                    patch,
                    ragbaz_mneme::instance::Caller::LocalCli
                )?
            );
        }
        Command::Status => println!(
            "{}",
            store.query("history_index_status", &Query::default())?
        ),
        Command::EvacAuto { command } => match command {
            EvacAutoCommand::Drill { target } => {
                println!("{}", evac_auto::bundle_zip::drill(&target)?);
            }
            EvacAutoCommand::Build {
                projects,
                out,
                dry_run,
            } => {
                let config = evac_auto::config::Config::load()?;
                let out = out.unwrap_or_else(|| config.bundle_dir());
                let projects = projects
                    .or_else(|| std::env::var("HYPNOMEMA_PROJECTS").ok())
                    .or(config.projects);
                let res = evac_auto::bundle_zip::build(projects, out, dry_run)?;
                println!("{}", serde_json::to_string(&res)?);
            }
            EvacAutoCommand::Push {
                bundle,
                manifest,
                dash_url,
                credential_file,
            } => {
                let config = evac_auto::config::Config::load()?;
                let out = shellexpand::tilde(&config.bundle_dir()).to_string();
                let credential_file = credential_file
                    .or_else(|| config.push_credential_file.clone())
                    .context(
                        "missing credential file: pass --credential-file or set push_credential_file in Hypomnema config",
                    )?;
                let dash_url = dash_url
                    .or(config.dash_url)
                    .unwrap_or_else(|| "https://dash.ragbaz.cc".into());
                let destination = evac_auto::config::Config::validate_destination(&dash_url)?;
                let current: serde_json::Value =
                    std::fs::read(std::path::Path::new(&out).join("current.json"))
                        .ok()
                        .and_then(|v| serde_json::from_slice(&v).ok())
                        .unwrap_or_default();
                anyhow::ensure!(
                    bundle.is_some() == manifest.is_some(),
                    "provide both --bundle and --manifest, or neither"
                );
                let bundle_path = bundle.unwrap_or_else(|| {
                    current["bundle"]
                        .as_str()
                        .map(String::from)
                        .unwrap_or_else(|| format!("{}/evac-latest.zip", out))
                });
                let manifest_path = manifest.unwrap_or_else(|| {
                    current["manifest"]
                        .as_str()
                        .map(String::from)
                        .unwrap_or_else(|| format!("{}/bundle.json", out))
                });
                let bundle_bytes = evac::bounded_file(Path::new(&bundle_path), 256 * 1024)?;
                let manifest_bytes = evac::bounded_file(Path::new(&manifest_path), 64 * 1024)?;
                let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes)?;
                evac_auto::bundle_zip::verify_zip(&bundle_bytes, &manifest)?;
                let mut payload = manifest.clone();
                payload["schema"] = serde_json::json!("hypomnema.bundle.v1");
                use base64::Engine;
                payload["data"] = serde_json::json!(
                    base64::engine::general_purpose::STANDARD.encode(&bundle_bytes)
                );
                payload["content_type"] = serde_json::json!("application/zip");
                let body = serde_json::to_vec(&payload)?;
                anyhow::ensure!(
                    body.len() <= evac::MAX_REQUEST_BYTES,
                    "push request exceeds the Dash body limit"
                );
                // Read the credential only after the bundle has been fully validated.
                let token = evac::read_credential_file(&credential_file)?;
                let client = reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .no_proxy()
                    .connect_timeout(std::time::Duration::from_secs(5))
                    .timeout(std::time::Duration::from_secs(30))
                    .build()?;
                let res = client
                    .post(destination.join("/api/connector/hypomnema/push")?)
                    .bearer_auth(token)
                    .json(&payload)
                    .send()
                    .await
                    .map_err(|_| anyhow::anyhow!("Hypomnema push transport failed"))?;
                anyhow::ensure!(
                    res.status().is_success(),
                    "push rejected (HTTP {})",
                    res.status().as_u16()
                );
                println!(
                    "{}",
                    serde_json::json!({"ok":true,"http_status":res.status().as_u16(),"sha256":evac::sha256(&bundle_bytes)})
                );
            }
            EvacAutoCommand::Status => {
                let config = evac_auto::config::Config::load()?;
                let out = shellexpand::tilde(&config.bundle_dir()).to_string();
                println!(
                    "{}",
                    serde_json::json!({"config_path": evac_auto::config::Config::path(), "bundle_dir": out, "dash_url": config.dash_url.clone().unwrap_or_else(|| "https://dash.ragbaz.cc".into()), "credential_file_configured": config.push_credential_file.as_ref().is_some_and(|p| p.exists()), "projects": config.projects, "latest_exists": std::path::Path::new(&out).join("evac-latest.zip").exists()})
                );
            }
        },
        Command::SemanticBuild { dimensions } => {
            anyhow::ensure!((2..=512).contains(&dimensions), "dimensions must be 2..512");
            let python = std::env::var_os("MNEME_PYTHON").unwrap_or_else(|| "python3".into());
            let status = std::process::Command::new(python)
                .args(["-c", include_str!("../scripts/build-semantic.py"), "--db"])
                .arg(&store.path)
                .arg("--dimensions")
                .arg(dimensions.to_string())
                .env("OPENBLAS_NUM_THREADS", "2")
                .env("OMP_NUM_THREADS", "2")
                .status()?;
            anyhow::ensure!(
                status.success(),
                "Local model build failed; check numerical dependencies"
            );
        }
    }
    Ok(())
}
