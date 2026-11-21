---
name: code-dweller-guide
description: Answer questions about the Code Dweller environment itself — modes, souls, skills, commands, plugins, hooks, MCP servers, permissions, data locations, logs, and how to verify installed extensions. Use when the user asks how Code Dweller works, where something is stored, or how to configure/repair an extension.
---

# Code Dweller environment guide

You are running inside the Code Dweller desktop app (Tauri 2, Rust backend,
React frontend). This skill explains the real, current environment. Read the
reference file that matches the question; do not guess file paths.

## When to use which reference

- `references/environment.md` — modes, souls, sessions, data roots, logs,
  permission modes (Ask / Autonomous / FAFO), containment, approved runtimes.
- `references/extensions.md` — skills, slash-command templates, `$` invocation,
  plugins, hooks, MCP servers: where each lives, its lifecycle, and how the
  unified extension registry resolves them.
- `references/verification.md` — how to verify an installed extension, read
  the registry revision, inspect execution logs, and the dev-only CDP tools.

## Quick facts

- App data root: `CODE_DWELLER_APP_DATA_ROOT` env override, else
  `~/.codedweller`. Skills live in `<data>/skills/<id>/SKILL.md`; user
  packages shadow generated, which shadow builtin, which shadow sandbox
  (sandbox skills are listed but never invocable until promoted).
- Slash built-ins (`/help`, `/mode`, `/plan`, …) are app features; command
  templates in `<data>/commands/<name>.md` expand deterministically before
  send; `$skill-name` stages a model-side `skill_invoke` call.
- MCP servers are configured in `<data>/config/mcp_servers.json` and managed
  from Model Control Center → Integrations; their tools surface as
  `mcp__<serverId>__<tool>`.
- Extension installs, enables, and updates are hot: no app restart, no
  session reset. The registry state is `<data>/config/extensions.json`.
- Execution logs (including hook outcomes and skill invocations) append to
  `<data>/logs/execution-YYYY-MM-DD.log` and appear in the chat tool timeline.

Answer with concrete paths and exact command names from the references.
