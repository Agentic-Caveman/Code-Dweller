# Flint Symbol Intelligence — Code Dweller vendor snapshot

This directory is the dev-local, portable dependency selected for the Code
Dweller LSP integration. It is separate from Code Dweller's in-tree Flint shell.

## Provenance

- Upstream: `https://github.com/Agentic-Caveman/flint.git`
- Base revision: `f14b5576315a4574ef8f98cfb22679ddb5b18b1b`
- Imported crates: `flint-core`, `flint-symbols`, `flint-runtime`.
- `UPSTREAM-SHA256.json` records each imported file before host-adapter patches.
  The root Cargo workspace manifest was narrowed to the three imported crates.
- Embedded pinned catalog/selection assets and source-test fixtures required by
  those crates are retained; no component binaries or build caches are vendored.

Both application and focused integration tests use workspace-relative paths to
this snapshot. No absolute developer checkout is a production dependency, and no
private Git fetch is required for these three crates during a clean build.
Registry dependencies remain governed by each consuming Cargo.lock.

## Local patch boundary

The host adapter patch supplies workspace reader/mutator injection and inert,
complete prepared-rename transaction export. It does not grant authority or
expose approval/application as model tools. Code Dweller supplies current session
scope, normal permission decisions, controlled process supervision and operator
review/transactional mutation. The normal standalone default behavior is retained
when no host adapter is supplied.

Do not refresh this directory by copying over patched files. Compare against the
recorded base, explicitly reapply/review the host patch, and run focused adapter
and application integration checks before changing the upstream base. Do not use
a standalone operator host as a harness fallback.
