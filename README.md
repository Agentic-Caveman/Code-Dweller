<p align="center">
  <img src="docs/assets/readme/code-dweller-logo.png" alt="Code Dweller" width="420" />
</p>

<p align="center">
  <img src="docs/assets/readme/code-dweller-wordmark.png" alt="Code Dweller" width="420" />
</p>

<p align="center">
  <strong>Give the model a cave. Make it prove what it changed.</strong>
</p>

<p align="center">
  A local-first desktop for AI agents that plan, code, browse, delegate,<br />
  and work across sessions without turning your machine into an unobservable black box.
</p>

<p align="center">
  <img alt="Tauri 2" src="https://img.shields.io/badge/Tauri_2-0B1220?style=for-the-badge&logo=tauri&logoColor=24C8DB" />
  <img alt="Rust" src="https://img.shields.io/badge/Rust-0B1220?style=for-the-badge&logo=rust&logoColor=white" />
  <img alt="React 19" src="https://img.shields.io/badge/React_19-0B1220?style=for-the-badge&logo=react&logoColor=61DAFB" />
  <img alt="TypeScript" src="https://img.shields.io/badge/TypeScript-0B1220?style=for-the-badge&logo=typescript&logoColor=3178C6" />
  <img alt="Bun" src="https://img.shields.io/badge/Bun-0B1220?style=for-the-badge&logo=bun&logoColor=FBF0DF" />
</p>

<p align="center">
  <a href="#why-code-dweller">Why Code Dweller</a> ·
  <a href="#see-code-dweller-in-action">Video</a> ·
  <a href="#three-ways-to-dwell">Modes</a> ·
  <a href="#flint-the-agent-shell">Flint</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#run-it">Run it</a>
</p>

<p align="center">
  <img src="docs/assets/readme/code-dweller-tauri.png" alt="Code Dweller desktop workbench showing repository state, agent tool execution, run review, and a Git diff" width="100%" />
</p>

<p align="center">
  <sub>The desktop workbench: repository state, tool execution, agent run review, and Git changes in one workspace.</sub>
</p>

### See Code Dweller in action

<p align="center">
  <a href="docs/assets/readme/code-dweller-showcase-v3.mp4">
    <img src="docs/assets/readme/code-dweller-showcase-poster.jpg" alt="Play the one-minute Code Dweller product showcase" width="100%" />
  </a>
</p>

<p align="center">
  <a href="docs/assets/readme/code-dweller-showcase-v3.mp4"><strong>Watch the 60-second product showcase (MP4)</strong></a>
</p>

<p align="center">
  <sub>Product tour and vision. Some imagery reflects planned features and platforms; the available desktop build is Windows-only.</sub>
</p>

---

## Why Code Dweller

Most AI assistants stop at a response. Code Dweller is a local-first desktop workbench where a model can inspect a project, use tools, delegate work, and show the evidence of what happened.

The transcript is only one surface. Sessions, agent runs, workspace state, permission decisions, tool results, Git changes, and review controls are visible parts of the same workflow. Bring your own local or hosted model; the workspace and tools do not depend on one model vendor.

> **The terminal is not the product. Chat is not the product.**  
> The product is the closed loop between intent, action, evidence, and user control.

### What sets it apart

| | |
|---|---|
| **Your choice of models** | Local GGUF inference and supported hosted providers share one model-control surface. |
| **Real agent runs** | Delegated work has its own session, transcript, status, workspace assignment, and review lifecycle. |
| **Inspectable action** | Tool timelines expose permissions, execution results, failure details, and file changes rather than reducing work to a final claim. |
| **Workspace ownership** | Use a direct project workspace or opt into isolated Main/worker workspaces and Git worktrees. Review, integration, and takeover are explicit operations. |
| **Flint** | A first-party agent shell interprets Bash-shaped commands through a structured parser, capability checks, and host execution boundaries. |
| **No built-in telemetry** | Code Dweller does not collect or report application usage analytics. Sessions and runtime records are stored locally; using hosted models or optional integrations makes the network requests those services require. |

## Three ways to dwell

The three modes change **how the workbench presents the same capabilities**. They are not separate execution engines or permission tiers. Tool access, containment, and workspace authority are enforced by the backend, regardless of presentation mode.

| Mode | Best for | What the UI emphasizes |
|---|---|---|
| **Caveman** | Conversation and exploration | A simpler surface and plain-language results; advanced capabilities remain available. |
| **Agentic Caveman** | Delegated, multi-step work | Run progress, operational evidence, and coordination surfaces. |
| **Code Dweller** | Repository work and detailed review | Code, Git, terminal, technical evidence, and diffs. |

## Built for work that continues

### Sessions and delegated agents

An agent run is a real child session—not a checklist row or a detached terminal. The Main agent can delegate, inspect a run's transcript and results, request corrections, or review an outcome. Session restoration, context controls, and execution history keep the work legible across turns.

### Workspaces you can reason about

Direct access and isolation are both supported; neither should be assumed silently. Private worker checkouts can keep concurrent edits separate from a project's working tree. Integration and takeover have their own recorded states, review obligations, and failure handling. The app exposes repository trees, branches, live diffs, tool output, and code views in dockable workspace panels.

### Models without a single-provider lock-in

The Model Control Center provides local model discovery and inference controls such as context length, GPU offload, batch sizing, and cache settings. Local GGUF models and configured hosted providers can be selected within the same app; availability and acceleration depend on the installed runtimes and hardware.

### Evidence, not just a success message

Tool calls are first-class timeline records. Execution status, permission outcomes, command evidence, and changes can be inspected directly, including per-turn edit counts and diffs. A failed command remains a failure; a worker's published result still has to pass its lifecycle checks.

### Customization and connections

Souls and Skills customize agent behavior and reusable workflows. The Cave Wall adds a visual workspace. The app also provides browser tools, voice integrations, MCP connections, and optional messaging bridges for Discord, Telegram, and WhatsApp. Some integrations require an explicit download, setup, or external service.

## Flint: the agent shell

Models overwhelmingly emit Bash-shaped commands. Windows overwhelmingly does not run Bash-shaped commands. Wrapping that mismatch in more prompt text does not make it a reliable execution layer.

So Code Dweller owns the shell.

**Flint** is a first-party Rust command runtime built specifically for tool-using agents. It owns the lexer, parser, AST, expansion engine, built-ins, executor, policy gate, and evidence seam.

```text
model command
    ↓
lex → parse → AST → expand → authorize → execute → evidence
```

Flint is **not** a full Bash implementation and not a separate interaction mode. Its language surface is driven by commands agents actually emit, with conformance tests and explicit unsupported-operation reporting.

- Bash-like pipelines, sequencing, quoting, expansion, globs, and redirection
- First-party core userland for common filesystem and text operations
- Policy decisions over semantic operations before I/O begins
- Brokered filesystem and process access instead of ambient host authority
- Structured, recoverable errors that tell the model what to rewrite
- Per-command evidence that joins the same timeline as every other native tool
- Windows-first execution; portability work remains in progress

## Architecture

```mermaid
flowchart LR
    M["Local GGUF or hosted model"] --> A["Agent runtime<br/>sessions · runs · context"]
    A --> T["Tool and capability pipeline"]
    T --> F["Flint agent shell"]
    T --> N["Native tools · MCP · browser"]
    F --> P["Containment preflight<br/>permission broker"]
    N --> P
    P --> H["Assigned workspace · process · network"]
    T --> E["Evidence timeline<br/>diffs · status · review"]
    P --> E
```

### Trust boundaries are product surfaces

Code Dweller treats authorization, containment, and workspace identity as distinct controls. These are enforced by the host, not by whichever interaction mode is selected.

- Permission modes include **Ask**, **Autonomous**, and **FAFO**; protected boundaries still apply.
- Workspace assignment and optional isolation govern where agent actions may run.
- Protected paths, credentials, host persistence, and external irreversible operations have additional controls.
- Secret-vault handling, redaction, and security diagnostics are part of the runtime.
- Git diffs, proposed changes, and review controls make edits inspectable; **not every write is automatically staged for approval**.

These controls reduce risk; they are not a guarantee that an AI agent cannot make mistakes. Review permissions and results before authorizing consequential actions.

## Run it

> [!IMPORTANT]
> **Windows is the only available desktop platform today.** Linux and macOS ports are planned, not available for installation or testing. Code Dweller remains under active development; do not assume a stable release or data migration contract.

### Prerequisites

- Windows 10 or 11
- [Bun](https://bun.sh/)
- A stable Rust toolchain
- Windows C++ build tools and the prerequisites required by [Tauri 2](https://v2.tauri.app/start/prerequisites/)

### Development

```powershell
bun install
bun run tauri dev
```

### Production build

```powershell
bun run build:installer
```

Use this command for distributable installers; it removes local account paths from the build and rejects the controller checkout.

**Do not treat the build itself as release acceptance.** Before distributing
to external users, run the [Windows execution release gate](docs/WINDOWS_RELEASE_GATE.md)
from a clean, committed source checkout:

```powershell
bun run release:gate
```

The gate requires real Windows process/TLS and workspace-authority smokes,
the full frontend/Rust/Flint test banks, packaged WebView2/Tauri IPC acceptance,
and exact source-commit/installer hashes. A failed or incomplete gate is
**NO-GO**, regardless of a successful installer build.

### Verification

```powershell
# Frontend contracts and regression suite
bun test tests

# Types and production frontend
bun x tsc --noEmit
bun run build

# Rust backend (internal Flint oracle corpus is not included in public mirrors)
cd src-tauri
cargo test
```

## License and contributions

The first-party Code Dweller software in the v1 community release is licensed
by Agentic Caveman under the GNU Affero General Public License, version 3 only
(`AGPL-3.0-only`). See [LICENSE](LICENSE) for the license and [NOTICE.md](NOTICE.md)
for copyright attribution. Third-party components and assets retain their
applicable terms; see [NOTICE.md](NOTICE.md) and
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). Release downloads must provide
access to the Corresponding Source for the exact binary version.

See [CONTRIBUTING.md](CONTRIBUTING.md) for the external code contribution policy.

## Repository map

```text
.
├── src/                         React desktop UI, stores, IPC, and view models
├── src-tauri/src/               Rust runtime, permission boundaries, tools, and agent runs
│   └── flint/                   First-party agent shell
├── tests/                       Bun contract and regression tests
├── the_cave/                    Agent artifact workspace, created in the
│                                project root the first time the app runs
├── docs/assets/readme/          Existing brand assets, screenshot, and video tour
└── scripts/                     Repository maintenance and corpus tooling
```

## Design principles

1. **Model output is a proposal, not authority.** Parse it, normalize it, gate it, and preserve what happened.
2. **State should have one owner.** Sessions, agent runs, workspaces, and execution history should not tell different stories.
3. **Errors are part of the agent protocol.** A structured correction loop beats silent fallback and fake success.
4. **Local and frontier are routing choices.** The rest of the product should not care where intelligence came from.
5. **Evidence beats vibes.** Completion means the requested outcome is visible and reviewable.

---

<p align="center">
  <img src="docs/assets/readme/code-dweller-wordmark.png" alt="Code Dweller" width="560" /><br />
  <strong>Your models can already talk.</strong><br />
  Code Dweller gives them somewhere to live.
</p>
