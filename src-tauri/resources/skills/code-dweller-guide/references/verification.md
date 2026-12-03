# Verification and troubleshooting reference

## Verify an installed extension

1. Registry: read `<data>/config/extensions.json` (install records, enabled
   state, hook approvals, always-on toggles, `registryRevision`). The
   Integrations → Plugins panel shows the same data with provenance and
   per-component status.
2. Skills: check the package directory exists under its origin root and the
   id appears in Cave Workshop → Skills (or `/skills`). Invoke once through
   `$<id>` and confirm the tool timeline shows the `skill_invoke` event.
3. Commands: `/` palette Commands group lists template commands; run one and
   confirm the expanded prompt in the transcript.
4. MCP: Integrations → MCP servers shows per-server status (disconnected /
   connecting / connected / error); only a connected server contributes
   `mcp__<serverId>__*` tools.
5. Hooks: the plugin detail view and the execution log record each hook's
   outcome (ran / skipped / denied / failed / timeout).

## Discover available tool families

Use `cave_tools_search` to inspect `browser` (in-app browser), `debug`
(development-only page tools), `web_search` (available search providers),
`verification` (project validation), or `mcp_tools` (connected MCP servers).
These families expose existing tools subject to the current run's authorization.

Extension and MCP setup, runtime diagnostics, background command management,
delegated worker management, and tracked-folder operations also have directly
available tools when exposed to the current run. Use their existing schemas
and authorization rather than assuming a discovery family is available.
For `mcp_tools`, first discover tool names, then request specific `toolNames`
to expose their schemas to the current inference run. The available tools
depend on platform, provider configuration, and connection state.

## Logs and session ids

- Execution events append to `<data>/logs/execution-YYYY-MM-DD.log`, one
  JSON line per event, each stamped with `sessionId` and `requestId` where
  applicable. The Runtime Logs panel indexes the same files.
- Request captures (raw provider traffic, when enabled) are under
  `<data>/logs/request-captures/`.
- Session files: `<data>/sessions/<sessionId>.json`.

## Dev-only CDP tools (never in release)

With the app launched via the debug Tauri config, the WebView exposes a
loopback CDP endpoint. The model-side tools `debug_attach`, `debug_dom`,
`debug_console`, `debug_network`, `debug_screenshot`, `debug_eval`,
`debug_drive`, `debug_detach` attach to that endpoint (loopback only) and
can inspect and drive the page; `debug_screenshot` persists the capture as a
session image asset. Outside dev these tools have no endpoint to reach.

## Troubleshooting boundaries

- A skill that does not appear: check origin roots and shadowing (a user
  copy hides a builtin of the same id), and that the package passes
  validation (Workshop shows the validation error). Sandbox skills are
  never invocable until promoted.
- A command that does not expand: ids must be kebab/snake lowercase; nested
  directories join with `:` not `/`. Frontmatter must be single-line scalars.
- An MCP server that will not connect: check the Integrations status and
  error text; stdio servers need their command resolvable on PATH; HTTP
  servers need a reachable URL. Auth needs are surfaced, never bypassed.
- Repair boundaries: user-owned files (skills, command templates, MCP
  entries, always-on toggles) can be edited directly; installed plugin
  packages under `<data>/plugins/` are managed by the lifecycle service —
  reinstall or update through it rather than editing package files, so the
  registry digest and approvals stay coherent.
- If an extension install reports a typed failure (download / validation /
  authorization / dependency / activation / connection / rollback), fix that
  layer; the manager never reports success on a partial install.
