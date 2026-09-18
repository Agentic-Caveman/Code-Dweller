<p align="center">
  <img src="public/readme/code-dweller-logo.png" alt="Code Dweller" width="420" />
</p>

<p align="center">
  <img src="public/readme/code-dweller-wordmark.png" alt="Code Dweller" width="420" />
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
  <a href="#three-ways-to-dwell">Modes</a> ·
  <a href="#flint-the-agent-shell">Flint</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#run-it">Run it</a>
</p>

<p align="center">
  <img src="public/readme/code-dweller-tauri.png" alt="The live Code Dweller Tauri app showing repository state, agent tool execution, task review, and a real Git diff" width="100%" />
</p>

<p align="center">
  <sub>The live Tauri app: repository state, tool execution, task review, and a real Git diff in one workspace.</sub>
</p>

---

## Why Code Dweller

Most AI coding tools begin and end with a chat transcript. Code Dweller treats the transcript as one surface inside a larger runtime.

The model can inspect a repository, form a plan, create durable tasks, delegate work, call native tools, browse, operate a terminal, propose edits, and return with evidence. You can see the same state the runtime sees—and keep consequential actions behind explicit policy and review gates.

> **The terminal is not the product. Chat is not the product.**  
> The product is the closed loop between intent, action, evidence, and user control.

### The short version

| | |
|---|---|
| **Bring your own intelligence** | Run local GGUF models, frontier models, or a deliberate mix of both. |
| **Work that survives the turn** | Plans, task state, subagents, sessions, skills, and scheduled Pulses persist beyond one response. |
| **Actions you can inspect** | Tool calls retain status, permission decisions, command evidence, semantic diffs, and failure context. |
| **Edits you can control** | Code mode can hold writes as proposals, show the exact diff, and wait for acceptance before touching disk. |
| **A shell built for agents** | Flint provides a first-party, corpus-derived command language with structured policy and I/O boundaries. |
| **Local-first by design** | Workspace state, local models, logs, and secrets stay on the machine unless an authorized operation sends them elsewhere. |

## Three ways to dwell

Code Dweller changes the runtime—not just the accent color—when you change modes.

| Mode | Best for | What changes |
|---|---|---|
| **Caveman** | Conversation, exploration, and direct tool use | A focused assistant loop with workspace-aware tools and visible execution. |
| **Agentic Caveman** | Multi-step work that needs planning and follow-through | Promotes work into phases and tasks, coordinates subagents, tracks dependencies, and carries evidence into review. |
| **Code Dweller** | Repository changes where the diff is the contract | Adds repo navigation, branch context, proposal-first writes, live diff review, and explicit accept/reject controls. |

## The good stuff

### An agent runtime, not a response loop

- Durable plans with phases, dependencies, task state, and repair paths
- Parent/worker execution lanes with scoped subagent context
- Evidence-aware verification and user review states
- Scheduled **Pulses** for recurring work and missed-run behavior
- Session restoration, compaction, and task-aware follow-ups

### One viewport for the whole job

- Repository tree with branch and working-tree state
- Proposal diffs and live Git diffs
- Task activity, reasoning state, and execution evidence
- Integrated terminal, browser, and code surfaces
- Dockable and detachable panels without splitting runtime identity

### Local models without the ritual

The Model Control Center discovers local model assets and exposes the controls that matter: context size, GPU offload, tensor split, batch sizing, cache types, flash attention, multimodal projectors, and memory projection. Local and frontier models live in the same routing surface instead of separate products.

### Tools that explain themselves

Tool calls are first-class timeline objects—not blobs pasted into assistant prose. Code Dweller correlates lifecycle events onto one row, preserves permission and exit state, records bounded evidence, and renders semantic views such as `+N/−N` file-edit summaries with expandable diffs.

### A workshop for behavior

- **Souls** define durable agent identity and operating behavior
- **Skills** package reusable procedures and domain knowledge
- **Pulses** schedule recurring intent
- **Cave Wall** provides a visual surface for marks, diagrams, images, and agent handoff

### Voice, messaging, and MCP

Code Dweller includes local voice building blocks, realtime voice paths, MCP server management, and bridge adapters for Discord, Telegram, and WhatsApp. These are runtime ingress and egress paths with session identity and authorization—not disconnected chat demos.

## Flint: the agent shell

Models overwhelmingly emit Bash-shaped commands. Windows overwhelmingly does not run Bash-shaped commands. Wrapping that mismatch in more prompt text does not make it a reliable execution layer.

So Code Dweller owns the shell.

**Flint** is a first-party Rust command runtime built specifically for tool-using agents. It owns the lexer, parser, AST, expansion engine, built-ins, executor, policy gate, and evidence seam.

```text
model command
    ↓
lex → parse → AST → expand → authorize → execute → evidence
```

Flint is intentionally not a claim of complete Bash compatibility. Its language surface is derived from commands agents actually emit, measured against a differential Bash oracle, and expanded when corpus or feedback-loop evidence demands it.

- Bash-like pipelines, sequencing, quoting, expansion, globs, and redirection
- First-party core userland for common filesystem and text operations
- Policy decisions over semantic operations before I/O begins
- Brokered filesystem and process access instead of ambient host authority
- Structured, recoverable errors that tell the model what to rewrite
- Per-command evidence that joins the same timeline as every other native tool
- Stable agent-facing semantics on a Windows-first host

The current frozen corpus was mined from **485 real `run_command` invocations** representing **407 unique sanitized command previews**. Historical commands are never persisted in the oracle or executed during mining; inert fixtures preserve the observed construct distribution safely.

See [`src-tauri/flint-oracle/`](src-tauri/flint-oracle/) and [`scripts/flint-mine-corpus.mjs`](scripts/flint-mine-corpus.mjs).

## Architecture

```mermaid
flowchart LR
    M["Local GGUF or frontier model"] --> A["Agent runtime<br/>plans · tasks · subagents"]
    A --> T["Semantic tool pipeline"]
    T --> F["Flint agent shell"]
    T --> N["Native tools · MCP · browser"]
    F --> P["Policy and permission broker"]
    N --> P
    P --> H["Workspace · processes · network"]
    T --> E["Evidence timeline<br/>diffs · status · review"]
    P --> E
```

### Trust boundaries are product surfaces

Code Dweller does not treat security as a single confirmation modal bolted onto arbitrary execution.

- Protected-path and host-persistence review
- Scoped read/write/process permissions
- Secret storage through the operating-system keyring and Windows DPAPI paths
- Secret sanitization and egress controls
- Autonomous pre-approval policies with visible scope
- Proposal gates for repository writes
- Tamper and session-security indicators in the UI

## Run it

> [!IMPORTANT]
> Code Dweller is currently **Windows-first** and under active development. There is no stable public release contract yet; internal interfaces and persisted data may change.

### Prerequisites

- Windows 10 or 11
- [Bun](https://bun.sh/)
- A stable Rust toolchain
- The platform prerequisites required by Tauri 2

### Development

```powershell
bun install
bun run tauri dev
```

### Production build

```powershell
bun run tauri build
```

### Verification

```powershell
# Frontend contracts and regression suite
bun test tests

# Types and production frontend
bun x tsc --noEmit
bun run build

# Rust backend and Flint oracle
cd src-tauri
cargo test
```

## Repository map

```text
.
├── src/                         React desktop UI, stores, IPC, and view models
├── src-tauri/src/               Rust runtime, security boundaries, tools, and agents
│   └── flint/                   First-party agent shell
├── src-tauri/flint-oracle/      Frozen corpus metadata and differential fixtures
├── tests/                       Bun contract and regression tests
├── docs/                        Specs, repair maps, and engineering audits
├── the_cave/                    Deep design documents and product reasoning
├── public/readme/          Current product and identity assets for GitHub
└── scripts/                     Repository maintenance and corpus tooling
```

## Design principles

1. **Model output is a proposal, not authority.** Parse it, normalize it, gate it, and preserve what happened.
2. **State should have one owner.** The transcript, task board, viewport, and backend should not tell different stories.
3. **Errors are part of the agent protocol.** A structured correction loop beats silent fallback and fake success.
4. **Local and frontier are routing choices.** The rest of the product should not care where intelligence came from.
5. **Evidence beats vibes.** Completion means the requested outcome is visible and reviewable.

---

<p align="center">
  <img src="public/readme/code-dweller-wordmark.png" alt="Code Dweller" width="560" /><br />
  <strong>Your models can already talk.</strong><br />
  Code Dweller gives them somewhere to live.
</p>
