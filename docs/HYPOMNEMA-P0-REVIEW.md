# Hypomnema P0 review — 2026-10-27

## Fixed and locally tested

- Private operator config; CLI/env override precedence; no credential output.
- Explicit repository roots and authored MVH inputs, no built-in host paths or
  README-to-intent inference; untracked paths included. Git queries bounded in
  time and output size; no source contents/transcripts copied.
- Self-contained ZIP with manifest, private files, concurrent-build lock,
  no-clobber immutable generations, atomic current pointer, unchanged-content
  reuse and 20-generation local retention.
- Structured/inline credential assignment redaction, short/password-like values
  included, PKCS#8 PEM and additional token families; whole-artifact fixture
  checks confirm operator credentials and source contents are not copied.
- Bounded ZIP/gzip parsing in Worker; each member hash, size and metadata
  independently verified before storage or reads. Traversal, duplicate projects,
  malformed manifests, expansion bombs and corrupted blobs rejected.
- Sink retention keeps 20 generations per instance on sequential pushes;
  cleanup is retried on later pushes. Concurrent writers can transiently exceed
  this count. No cross-service R2 lifecycle rule is installed by this code.
- Signed-in browser list/read/download API checks current membership before R2
  access, keeps credentials server-side, and returns private/no-store responses.
  UI reads verified content, safely renders Markdown, and colors JSON client-side.
- MCP get_mvh returns actual verified content, verify_bundle checks all members,
  hashed-token tenant isolation preserved. These are read tools, not attestation.
- Duplicate chain migration corrected for fresh databases after read-only
  inspection of remote migration names and all three chain columns. Legacy
  result formats reconciled; two broken test assertions corrected, not removed.
- Offline drill copies and recovers solely from the staged ZIP. Cross-repository
  test hides both original checkout and source handoff before recovery.

## Verification and deployment boundary

Mneme tests, format and strict clippy; Dash's complete 128-test suite,
typecheck, Vite build and Wrangler deployment dry-run pass locally.
The cross-repository drill uses the real Rust producer with a real SQLite/D1
adapter and an in-memory R2 binding. It is NOT a live Cloudflare round trip.
Build sibling Mneme first (or set MNEME_BIN) to include that drill; standalone
Dash CI explicitly skips only the cross-repository test when no binary exists.

Production schema was queried read-only. No production code, schema or data was
changed in this pass. Remote migration history includes newer features not in
this checkout, so blindly deploying the whole Worker risks removing live work.
Reconcile the deployed release with this checkout before a production rollout
and live upload/download drill. Do not claim evacuation-ready until that passes.

## Host installation verified

Updated `~/.local/bin/mneme` by atomic replacement, without stopping services.
Private config now names the Mneme root and an agent-authored handoff, explicitly
not operator attestation. The headless `hypomnema-stage.timer` is enabled for
five-minute local refreshes; its service completed successfully. Upload stays
explicit. A staged 1,543-byte bundle recovered into
`/srv/ragbaz/tmp/hypomnema-recovery-20261027-0943` in 13 ms without source-file
access. These host measurements are not a USB benchmark or a cloud drill.

## Remaining limitations, not hidden guarantees

Redaction remains heuristic, not proof of absence. Reference targets may not
exist on a cold machine; handoffs must contain enough local explanation to stand
alone. File paths are relocation hints, not instructions to fetch or execute.
Staging is a local metadata refresh, not autonomous LLM distillation. Signing,
encrypted sinks, code/diff backups, and hostile-host recovery are not implemented.
