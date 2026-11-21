# Extensions reference (skills, commands, plugins, hooks, MCP)

All extension kinds are indexed by one unified registry. Its persisted state
is `<data>/config/extensions.json`; every mutation publishes a new monotonic
`registryRevision` and emits an `extensions-changed` event. Composer
surfaces, Cave Workshop, the Integrations panels, and the model-facing tool
list all resolve against the same snapshot.

## Skills

- Native format: `skills/<id>/SKILL.md` — frontmatter `name` (must equal the
  directory id), `description` (required, ≤1024 chars), optional
  `disable-model-invocation: true` (composer-only skill: the agent's
  `skill_invoke` tool refuses it; `$` and `/` user dispatch still work).
  Optional siblings: `references/`, `scripts/`, `assets/`.
- Discovery priority: user (`<data>/skills`) > generated
  (`<data>/skills/generated`) > builtin (bundled with the app) > sandbox
  (`<data>/skills/sandbox`, listed but not invocable until promoted).
  Same-id shadowing is surfaced, never silent.
- Authoring: Cave Workshop → Skills → New skill (name, when-to-use
  description, instructions are all required). Editing is user-origin only,
  with conflict-safe saves.
- Invocation: typing `$` in the composer opens the skills picker; selecting
  stages a chip; sending triggers exactly one model-side `skill_invoke` tool
  call. Skills also appear under the `/` palette's Skills group. Legacy
  `/skill <id>` text dispatch still works.

## Command templates

- `.md` files in `<data>/commands/` (nested dirs join with `:` —
  `review/code.md` → `/review:code`). Plugin packages may contribute command
  directories.
- Frontmatter: `description`, `argument-hint`, `allowed-tools` (hint only —
  never a privilege grant), `model` (hint only), `skills` (auto-mounted skill
  ids). Body placeholders: `$ARGUMENTS` (full argument string), `$1`…`$9`
  (positional, including multi-digit indexes such as `$10`). `$$` escapes a literal `$`. Arguments given with no
  placeholder are appended under a "User arguments:" block.
- Expansion is deterministic and happens before the message is sent; the
  transcript keeps what the user typed.

## Plugins

- Native manifest: `.code-dweller/plugin.json` inside the package root, with
  `schemaVersion`, `id`, `version`, and component directories (`skills`,
  `commands`, `hooks`, `mcpServers`, `agents`). Safe import also recognizes
  `.codex-plugin/plugin.json`, `.zcode-plugin/plugin.json`, `.claude-plugin/plugin.json`, bare
  `plugin.json`, and standalone skill folders; anything unsupported in those
  formats is reported precisely, not guessed. Imported manifests may declare
  `skills` as an explicit array of relative skill directories (including nested
  categories); only the listed skills become registered. Native Code Dweller
  manifests still declare `skills` as a single directory path.
- Codex manifests use package-root-relative `./skills/`, `./commands/`,
  `./agents/`, and `./.mcp.json` pointers. Codex's conventional `skills/`
  and `.mcp.json` are also discovered when the manifest omits them. MCP
  servers are namespaced and disabled pending explicit review. Only hooks
  that already conform to Code Dweller's validated hooks format can be
  imported; Codex shell-string/event hooks, inline declarations, and
  `.app.json` connected-app references are not activated and are reported
  as inspection diagnostics. No marketplace catalog/import is provided.
- Install sources: local directory, Git URL, GitHub URL. Packages install to
  `<data>/plugins/<id>/`; mutable data goes to `<data>/plugins-data/<id>/`.
- Lifecycle is hot: install/enable/disable/update/uninstall never restart the
  app, kill a session, or reset a conversation. Updates stage first and roll
  back on failure. Disabling removes contributions from subsequent
  resolution but keeps files and settings; uninstall removes owned files and
  owned MCP registrations without touching user-defined entries.
- Agent tools: `extension_list`, `extension_inspect`, `extension_install`,
  `extension_enable`, `extension_disable`, `extension_uninstall`,
  `extension_verify` (permission-gated; installs require explicit approval).

## Hooks

- Events: `SessionStart`, `UserPromptSubmit`, `PreToolUse`,
  `PermissionRequest`, `PostToolUse`, `PostToolUseFailure`, `Stop`.
- Two operation classes: declarative (context injection / notification — no
  subprocess) and argv subprocess (JSON on stdin, validated JSON/exit status
  on stdout, explicit trust, timeout, output cap, environment allowlist).
  Shell-string hooks are not supported.
- Executable hooks require explicit per-content approval regardless of
  origin; a Git checkout containing `hooks/hooks.json` never executes
  anything just by being opened. `PreToolUse` may add constraints or request
  denial but cannot override protected hard-denies or rewrite approved
  calls; `PermissionRequest` hooks advise only — they cannot impersonate the
  human approver.
- Always-on skills (e.g. an always-on instruction package) are opt-in per
  package and off by default; toggling is honored at the next event boundary
  without a restart and never rewrites past transcript.

## MCP servers

- Configured in `<data>/config/mcp_servers.json`; managed in Model Control
  Center → Integrations → MCP servers; auto-connected at startup when
  enabled. Transports: stdio and HTTP.
- Tools are namespaced `mcp__<serverId>__<toolName>` and reach the model
  through the tool registry (`cave_tools_search` exposes families).
- Plugin-owned servers carry their owning plugin id; disabling or
  uninstalling the plugin stops only its own server process and withdraws
  only its own tools. `registered` ≠ `connected` ≠ `verified usable` — the
  Integrations panel shows the actual state.
