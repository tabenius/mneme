# Hypomnema configuration

`mneme evac-auto build`, `push`, and `status` read
`$XDG_CONFIG_HOME/hypomnema/config.json` (normally
`~/.config/hypomnema/config.json`). Override the path with `HYPNOMEMA_CONFIG`.
The file must be a regular file with no group/other permissions (`chmod 600`).
Never put this file in a repository, handoff or bundle.

```json
{
  "dash_url": "https://dash.ragbaz.cc",
  "push_credential_file": "/private/path/connector-push-token",
  "bundle_dir": "~/.local/state/hypomnema",
  "projects": "mneme",
  "roots": ["/path/to/mneme"],
  "handoffs": { "mneme": "/private/path/mneme.json" }
}
```

All settings are optional. Precedence: CLI flags, config, defaults. The token is
never an environment variable or an inline config value: it must be a plain
bearer token in an owner-only regular file (0600, at most 4096 bytes), supplied
as `--credential-file` or `push_credential_file`. Environment overrides exist
only for `HYPNOMEMA_CONFIG`, `HYPNOMEMA_BUNDLE_DIR` and `HYPNOMEMA_PROJECTS`
(build filter). Projects is a comma-separated filter on discovered worktrees,
not a repository discovery list. The destination is pinned to
`https://dash.ragbaz.cc`; no proxy or redirect is followed.

`roots` explicitly selects repositories whose worktrees may be observed; when
omitted, only the current repository is used. There are no built-in host paths.
`handoffs` maps a worktree/project basename to a full MVH JSON file matching
`schemas/mvh.schema.json`. Treat these as authored claims, not attestation.
Without an input, intent remains explicitly unknown: README titles and commits
are not inferred goals or decisions. Git contributes branch/HEAD/dirty status
and changed paths, including untracked non-ignored files, never file contents.

Build publishes a self-contained ZIP (`bundle.json` + `mvhs/*.json`) and an
atomic `current.json` pointer. Unchanged handoffs reuse the last generation.
Only the newest 20 generated generations are retained locally; use a private
bundle directory (0700). Every file is private (0600).

```sh
mneme evac-auto build
mneme evac-auto status
mneme evac-auto drill --target /path/to/a-new-recovery-directory
# Separate, explicit operation; uploads to HTTPS Dash only:
mneme evac-auto push --credential-file /private/path/connector-push-token
```

`drill` reads only the pre-staged ZIP and its embedded manifest, verifies it,
copies it and writes project handoffs into a fresh directory. It never follows
old worktree paths, reads source files or executes historical commands. It does
not recover uncommitted source code: this is a continuity memo, not a backup.

For headless five-minute staging, install `deploy/hypomnema-stage.service` and
`.timer` into `~/.config/systemd/user/`, then enable the timer. Configure roots
first. The service builds locally, never uploads, and skips unchanged content;
it does not run an LLM or infer project intent. Its sandbox allows writing only
the default staging directory; adjust `ReadWritePaths` for a custom location.

`mneme evac-auto status` reports paths and credential presence, never its value.
Build never uploads; `push` remains explicit. Fish need not export the secret.
