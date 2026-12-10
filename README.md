<p align="center">
  <img src="assets/readme/code-dweller-logo.png" alt="Code Dweller" width="420" />
</p>

<p align="center">
  <img src="assets/readme/code-dweller-wordmark.png" alt="Code Dweller" width="420" />
</p>

<p align="center">
  <strong>Give the model a cave. Make it prove what it changed.</strong>
</p>

<p align="center">
  A local-first desktop workbench for AI agents that plan, code, browse, delegate,<br />
  and keep working across sessions, without turning your machine into an unobservable black box.
</p>

<p align="center">
  <a href="https://agenticcaveman.com"><strong>agenticcaveman.com</strong></a><br />
  <sub>Download the Windows installer · Official website</sub>
</p>

<p align="center">
  <img alt="Tauri 2" src="https://img.shields.io/badge/Tauri_2-0B1220?style=for-the-badge&logo=tauri&logoColor=24C8DB" />
  <img alt="Rust" src="https://img.shields.io/badge/Rust-0B1220?style=for-the-badge&logo=rust&logoColor=white" />
  <img alt="React 19" src="https://img.shields.io/badge/React_19-0B1220?style=for-the-badge&logo=react&logoColor=61DAFB" />
  <img alt="TypeScript" src="https://img.shields.io/badge/TypeScript-0B1220?style=for-the-badge&logo=typescript&logoColor=3178C6" />
  <img alt="Bun" src="https://img.shields.io/badge/Bun-0B1220?style=for-the-badge&logo=bun&logoColor=FBF0DF" />
</p>

<p align="center">
  <a href="#why-code-dweller">Why</a> ·
  <a href="#an-agent-you-can-let-run">Trust</a> ·
  <a href="#edits-you-can-review-and-reverse">Review &amp; undo</a> ·
  <a href="#delegation-with-isolation">Delegation</a> ·
  <a href="#any-model-your-hardware">Models</a> ·
  <a href="#flint-the-agent-shell">Flint</a> ·
  <a href="#companion-projects">Companion projects</a> ·
  <a href="#roadmap">Roadmap</a> ·
  <a href="#installation">Install</a>
</p>

<p align="center">
  <img src="assets/readme/code-dweller-tauri.png" alt="Code Dweller desktop workbench showing repository state, agent tool execution, run review, and a Git diff" width="100%" />
</p>

<p align="center">
  <sub>The desktop workbench: repository state, tool execution, agent run review, and Git changes in one workspace.</sub>
</p>

### See Code Dweller in action

<p align="center">
  <a href="assets/readme/code-dweller-showcase-v3.mp4">
    <img src="assets/readme/code-dweller-showcase-poster.jpg" alt="Play the one-minute Code Dweller product showcase" width="100%" />
  </a>
</p>

<p align="center">
  <a href="assets/readme/code-dweller-showcase-v3.mp4"><strong>Watch the 60-second product showcase (MP4)</strong></a>
</p>

<p align="center">
  <sub>Product tour and vision. Some imagery reflects planned features and platforms; the available desktop build is Windows-only.</sub>
</p>

---

## How to read this README

Every capability below is labeled so you know what you are getting.

| Label | Meaning |
|---|---|
| **Available** | Implemented and usable today, in Code Dweller or in a publicly accessible companion repository. |
| **Preview** | Early and usable; any platform or access limitations are stated with the project. |
| **Private repository** | Developed separately, but not publicly accessible yet. |
| **In development** | Being built now; not part of this release. |
| **Planned** | Designed and committed to, not started or not shipping yet. |

Anything not labeled in the feature sections is **Available**. The [Roadmap](#roadmap) is the only place that describes work outside this release.

---

## Why Code Dweller

Most AI assistants stop at a response. Code Dweller is a local-first desktop workbench where a model can inspect a project, use tools, delegate work, and show the evidence of what happened.

The transcript is only one surface. Sessions, agent runs, workspace state, permission decisions, tool results, Git changes, and review controls are visible parts of the same workflow. Bring your own local or hosted model; the workspace and tools do not depend on one model vendor.

> **The terminal is not the product. Chat is not the product.**
> The product is the closed loop between intent, action, evidence, and user control.

### What sets it apart

| | |
|---|---|
| **An agent you can let run** | Layered permissions, protected boundaries the agent cannot talk its way past, and a secret vault that keeps credentials out of model reach. |
| **Edits you can reverse** | Review changes per file, or undo an entire assistant turn exactly. Undo refuses rather than guessing if you have edited the files since. |
| **Delegation with isolation** | Subagents run with least-authority profiles, optionally in their own Git worktrees, and their work is reviewed before it lands. |
| **Any model, your hardware** | Local llama.cpp on CUDA, ROCm, SYCL, Vulkan, or CPU, plus OpenAI, Anthropic, Google, xAI, OpenRouter, and subscription logins, in one loop. |
| **Evidence you can query** | Every tool call lands in a durable, searchable log. Exact output stays addressable by tool-call ID even after the UI prunes it. |
| **Flint** | A first-party agent shell that parses every command before it runs and routes every effect through the app's policy. |
| **No built-in telemetry** | Code Dweller does not collect or report application usage analytics. Sessions and runtime records are stored locally; using hosted models or optional integrations makes the network requests those services require. |

## Three ways to dwell

The three modes change **how the workbench presents the same capabilities**. They are not separate execution engines or permission tiers. Tool access, containment, and workspace authority are enforced by the backend, regardless of presentation mode.

| Mode | Best for | What the UI emphasizes |
|---|---|---|
| **Caveman** | Conversation and exploration | A simpler surface and plain-language results; advanced capabilities remain available. |
| **Agentic Caveman** | Delegated, multi-step work | Run progress, operational evidence, and coordination surfaces. |
| **Code Dweller** | Repository work and detailed review | Code, Git, terminal, technical evidence, and diffs. |

## An agent you can let run

Autonomy is only useful if the boundaries hold. Code Dweller treats authorization, containment, and workspace identity as separate controls, enforced by the host and not by whichever mode or model is active.

- **Three permission postures.** `Ask` (default), `Autonomous`, and `FAFO`. Even `FAFO` cannot cross protected boundaries, and agent-originated changes to permission controls are hard-denied.
- **Approvals that mean what they say.** Decisions are once, session, or standing, with timeouts and cancellation handled explicitly. A plan approval is not a blanket approval for later tool effects.
- **Protected paths and writable roots.** Writes are checked against the workspace, additional authorized roots, and protected boundaries before anything is mutated.
- **Installing is not executing.** Adding a plugin runs none of its code. Executable hooks need approval tied to their exact content, and a hook can never answer a permission prompt on your behalf.
- **Persistence needs explicit approval.** Scheduled tasks, services, Startup entries, and Run keys go through a typed review path; ordinary shell approval does not authorize surviving a reboot.
- **Secrets stay out of model reach.** A secret vault keeps raw values separate from handles, a sanitizer detects credential formats, and a loopback egress proxy blocks vaulted values from leaving in inspectable traffic.

These controls reduce risk; they are not a guarantee that an AI agent cannot make mistakes. The egress proxy inspects plaintext proxy-routed traffic and does not inspect HTTPS. Review permissions and results before authorizing consequential actions.

## Edits you can review and reverse

- **Two edit policies.** `Ledger` (default) applies edits immediately with undo evidence. `Staging` holds every edit as a pending diff until you accept it, with per-file Accept/Reject and Accept All/Reject All.
- **Review comments go back to the agent.** Attach comments to diff rows and send them straight to the composer.
- **Exact assistant-turn undo.** Before mutating, Code Dweller records durable before/after evidence and content-addressed blobs. Undo checks each file against the turn's final state and fails closed on missing evidence, ambiguity, or concurrent changes rather than restoring guessed bytes.
- **Edits are anchored to what the agent read.** `edit_file` requires a current-read base token and an exact match, so an agent cannot silently overwrite changes you made in the meantime. Multi-file patches validate fully before any file is promoted.
- **App-state snapshots** are taken at risky moments (before restore, before import overwrite, at autonomous-session start, and around protected knowledge and Soul writes).

Not every write path is staged for approval: a generic fallback write commits directly and records display evidence. Staging governs the Code Mode file-tool path.

## Delegation with isolation

An agent run is a real child session, not a checklist row or a detached terminal.

- **Least-authority profiles.** Each delegation is bound to a Soul and one of `inspect`, `artifact`, `edit`, `execute`, or `full`. Profiles can only narrow what the product allows; read access never quietly grants command execution.
- **Private worktrees when you want them.** Mutating workers can take a snapshot of your parent-visible Git tree (including dirty files) and work in a detached worktree. Integration targets the recorded parent lineage, and conflicts keep the workspace and evidence instead of discarding them.
- **A real review lifecycle.** Accept, send a correction that continues the same run, stop and recover retained work, or take over and finish the job yourself. Takeover is not acceptance.
- **Shared workspaces stay honest.** The shared-parent default does not pretend edits were isolated, and private placement fails with a typed error on a non-Git target instead of silently switching.

## Any model, your hardware

- **Local inference.** Managed llama.cpp servers with capacity-aware admission (context, parallel slots, estimated VRAM), so a busy model returns a typed capacity error rather than falling over. Runtime lanes cover CUDA, ROCm, SYCL, Vulkan, and CPU-only.
- **Model Control Center.** Local library, a Hugging Face explorer, frontier providers, integrations, and parser settings in one place, with controls such as context length, GPU offload, batch size, and cache settings.
- **Hosted providers.** OpenAI, ChatGPT, Cline Pass, xAI, Claude subscription, Anthropic, Google, and OpenRouter, including subscription logins via OAuth kept separate from API keys.
- **One tool loop.** Provider streams are normalized into the same text, reasoning, tool-call, and usage signals, so the workbench does not care where intelligence came from.
- **Context that survives long sessions.** Automatic compaction keeps assistant tool calls paired with their results, and a context meter warns before you hit the wall.

Availability and acceleration depend on the installed runtimes and hardware. Local embeddings use a local sidecar and fail with a typed error when no model is loaded; they never fall back to a cloud service.

## See exactly what happened

- **Runtime Logs** is a first-class view over a searchable SQLite index of execution and provenance records, filterable by session, run, and tool call. The source logs are never modified by indexing.
- **Durable tool evidence.** Exact output stays addressable by tool-call ID, with coverage and source identity (`sha256`, byte length) so a reader knows what was actually seen versus summarized.
- **Ordered timelines.** Inference and execution events share per-run sequence numbers, so what you see on screen matches what happened, in order.
- **Run review shows attributed diffs** captured at execution time, not reconstructed later from whatever is on disk.

## Built for work that continues

- **Sessions and an inbox.** Queued human, agent, and workflow inputs belong to the session and survive cancellation and restart, without gaining system authority just because they share a transport.
- **Pulse.** A native scheduler that runs recurring work (agent-run review, project status summaries, browser research, custom tasks, skill-sandbox cleanup) with retry, busy deferral, and failure thresholds. It defers rather than competes when a local model is under pressure.
- **Plans.** Accept or reject an agent's plan before it starts, separately from tool permissions.
- **Messaging bridges.** Optional Discord, Telegram, and WhatsApp bridges for remote review and task assignment. Bridge identities are admitted by the host and never come from model-supplied arguments.
- **Session recovery.** Deleted sessions go to a trash you can restore from.

## A workbench, not just a chat window

- **Managed browser.** A tabbed in-app browser (Windows/WebView2) with agent tools for snapshots, navigation, scraping, and interaction, plus a separate debug bridge for console, network, and DOM inspection. Reading a page and executing script or submitting a form are distinct, separately gated actions.
- **Artifact preview.** Generated HTML opens in a sandboxed preview window with scripts allowed, no host IPC, and an opaque origin.
- **Symbol-aware editing.** Project language services provide symbol overview, find, references, and rename. Renames are previewed and applied as an exact write transaction rather than a blind text replace.
- **Cave Wall.** A painting library and screen-annotation overlay with pens, shapes, text, redactions, and images, and painting-to-chat capture for showing the agent exactly what you mean.
- **Knowledge store.** A local, typed knowledge graph that persists across sessions, with optional local embeddings.
- **Extensibility.** MCP tool servers (stdio and streamable HTTP), plugins, skills (`SKILL.md` directories), hooks, slash commands, and Souls that shape agent behavior.
- **Voice.** Optional local text-to-speech through a separately built helper.

Some integrations require an explicit download, setup, or external service. The image generation tool sends its prompt to OpenAI through a connected ChatGPT subscription, even during a local-model conversation.

## Flint: the agent shell

Models overwhelmingly emit Bash-shaped commands. Windows overwhelmingly does not run Bash-shaped commands. Wrapping that mismatch in more prompt text does not make it a reliable execution layer.

So Code Dweller owns the shell.

**Flint** is a first-party Rust command runtime built specifically for tool-using agents. It owns the lexer, parser, AST, expansion engine, built-ins, executor, policy gate, and evidence seam.

```text
model command
    ↓
lex → parse → AST → expand → authorize → execute → evidence
```

### What Flint does for you today

- **Understood before it runs.** Commands are parsed and classified, so the app knows what a command would do before any I/O starts.
- **Rejected, never guessed.** Unsupported syntax fails with a structured error and a rewrite hint. It is never handed to another shell, partially executed, or reported as a success.
- **Brokered effects.** File and process access go through the host's policy boundary instead of ambient authority.
- **Optional containment.** Flint is the only shell that supports launching under a dedicated-user containment backend. If containment is requested and cannot be set up, you get an error, not a silent downgrade.
- **Bounded.** Per-request ceilings (32 processes, 64 MiB observed output), a foreground budget (120 seconds by default), and long commands that continue as managed background jobs you can read, wait on, or stop.
- **On the same timeline.** Per-command evidence joins the same record as every other native tool.
- **Your choice of shell.** `run_command` can use Flint, PowerShell, or WSL2. All three work; Flint is the one built to be understood and governed by the host.

### Current limits

Flint is a **batch** shell today, not an interactive one. Bash-like pipelines, sequencing, quoting, expansion, globs, and redirection work. `for` loops and here-documents are rejected with a typed error. A downstream `head` does not cancel an upstream long-running process. Windows-first execution; portability work remains in progress.

### Beyond Code Dweller

Flint is designed to be good in any harness and its best inside Code Dweller. A host-neutral standalone Flint, with no Code Dweller dependencies, exists as a preview in a separate repository that is not yet public. It is intended to let other agent harnesses embed the same runtime and bring their own approval UI. The Code Dweller version is built natively into the app: its command semantics feed Code Dweller's permission gate, its effects route through Code Dweller's workspace policy, and its evidence lands in Code Dweller's timeline. See [Companion projects](#companion-projects) and the [Roadmap](#roadmap).

## Companion projects

Code Dweller is part of a small family of projects. Each lives in its own repository so none of them depends on this app.

| Project | Status | What it is |
|---|---|---|
| **Flint** | Private repository | The agent-native command language and governed execution runtime, packaged to run standalone and embed in any agent harness. Windows x64 first; Linux and macOS to follow. |
| **LoopBench** | Private repository | A neutral, cross-harness benchmark that measures how well agent *harnesses* (not models) sustain long tool loops. |
| **ResourceLens** | In development | A Windows diagnostic recorder for GPU, thermal, and crash evidence. Early; not yet public. |

### LoopBench: measuring the harness

There are many benchmarks for models and almost none for the harness around them. LoopBench runs the same seeded task, the same prompt, and the same model inside each harness under test (Code Dweller, OpenClaw, Hermes Agent, OpenCode, or anything that can open a directory and use file tools), then scores the result **outside every harness**, from the filesystem end state of a sandbox workspace. No harness grades itself.

- **Four seeded task families:** a sequential pointer chase (`relay-ledger`), precise targeted edits with traps (`patch-parade`), retrieval across scattered notes with decoys (`fact-weave`), and audit-then-repair recovery from broken prior progress (`resume-wreck`). Each comes in three sizes.
- **Re-scorable and frozen.** Scoring is a pure function of the workspace and seed, with no answer keys on disk, and task versions are frozen so old and new results never mix.
- **A tool for deciding, not a leaderboard.** A score is only meaningful within one machine, one model file, one seed, and one version. The question it answers is "given my model and my machine, which harness should I run my work on?"

LoopBench is deliberately hosted outside every harness's repository, including this one. Code Dweller's Runtime Logs can supply the optional tool-call telemetry LoopBench accepts, and that telemetry never affects the file-derived score.

## Roadmap

These items are **not part of this release**. They are listed so you know where Code Dweller is heading.

| Item | Status | What it is |
|---|---|---|
| **Standalone Flint, full release** | Preview now | A host-neutral Flint runtime that any agent harness can embed, with configurable authority, isolation, and approvals supplied by the host. The `foundation-1` preview is developed in a private repository; public availability, signed packages, and more platforms are still ahead. |
| **Fuller Flint language** | Planned | Loops, conditionals, functions, and here-documents with Flint's own predictable semantics, as a defined language profile. |
| **Flint as a human shell** | Planned | An interactive prompt with normal OS authority and executable discovery for people at a terminal, from the same runtime. Planned after this release. |
| **ResourceLens** | In development | A Windows diagnostic recorder for GPU, thermal, and crash evidence, intended to pair with Code Dweller's agents and later with PSOI. Early. |
| **Project-Specific Operational Intelligence (PSOI)** | Planned | Persistent, per-project awareness of how tests and commands normally behave: test discovery, a watchdog that learns normal durations and tells slow from stalled from hung, an execution ledger, proactive diagnostics that alert the agent early, and change-aware test selection. Extends to builds, Git operations, and dependency installs. |
| **Linux and macOS** | Planned | The available desktop build is Windows-only. |

This release already ships the foundations PSOI builds on: managed background jobs, the searchable runtime log index, the local knowledge store, and the Pulse scheduler.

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

## Installation

> [!IMPORTANT]
> **Available platform: Windows 10/11 (64-bit).** Linux and macOS support is planned. Code Dweller remains under active development; do not assume a stable data migration contract between versions.

### Download Code Dweller (recommended)

1. Download the latest Windows `.exe` installer from the official Code Dweller website, [agenticcaveman.com](https://agenticcaveman.com).
2. Run the installer.
3. Launch Code Dweller.

Code Dweller checks for signed updates automatically. You can install new versions directly through the application.

### Build from source

Prerequisites:

- Windows 10/11
- [Bun](https://bun.sh/)
- Rust toolchain
- Windows C++ build tools and [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/)

Clone the repository, enter its directory, and run:

```powershell
bun install
bun run build:installer
```

The Windows installer will be generated under `src-tauri/target/release/bundle/nsis/`.
Run the generated installer to install Code Dweller.

### Development

For contributors who want to run and modify the application:

```powershell
bun install
bun run tauri dev
```

This starts Code Dweller in development mode. It is not the recommended installation method for regular users.

### Verification tiers

| Command | Purpose |
| --- | --- |
| `bun run verify:dev` | Fast development checks |
| `bun run verify:pr` | Public contributor verification |
| `bun run verify:extended` | Extended qualification; requires the private Flint oracle corpus |
| `bun run release:gate` | Full production release qualification |

The public contributor command remains available as:

```powershell
bun run verify:public
```

This Windows x64 verification command uses the locked dependencies, complete
frontend suite, production frontend build, native shim and debug app runner,
ordinary Rust tests, and the 23-case [public Flint differential subset](src-tauri/flint-public-fixtures/differential-v1.json).
Install Git for Windows (including Bash), Bun 1.4.0, Rust 1.98.0 MSVC, and the
Windows C++/Tauri prerequisites. Run the command on an elevated clean Windows
machine or disposable VM with no existing Code Dweller sandbox account. The
harness provisions its own sandbox binding and credentials, installs ripgrep
if missing, and verifies SID-bound cleanup. It does not adopt an existing
installation. Windows CI runs the public verification command, with dependency
caches and fail-closed change detection. Only narrowly defined metadata-only
changes or an identical previously verified merge tree can reuse verification;
production release qualification is not replaced by cached CI results.

For independent live authorization verification, from a clean committed checkout:

```powershell
bun run verify:public --ipc
```

This builds separate unsigned release-profile executables and runs the existing
WebView2/Tauri acceptance harness with disposable app data. The test-only CDP
binary is never a distributed installer. Public verification does not require
private signing keys or the internal Flint oracle corpus and is **not** full
production release certification. The internal release gate retains all its
existing acceptance and signing requirements.

## Licensing, Contributing, and the Code Dweller Ecosystem

### License

Code Dweller is licensed under the **GNU Affero General Public License v3.0 (AGPLv3)**. You can use, modify, and self-host it freely under those terms.

### Commercial licensing

If your organization can't use AGPLv3 software, a separate commercial license is available. Contact ghost@agenticcaveman.com to discuss terms.

### Contributing

Contributors sign the [Individual Contributor License Agreement](./CLA.md) before a pull request can be merged. The CLA is a **license grant, not a copyright assignment**: you keep ownership of your work and can use it elsewhere. It lets the Project Owner distribute Contributions under AGPLv3 and under commercial terms, which is what makes commercial licensing possible. Contributors are not compensated for such use. See the CLA for the full terms.

To sign, post this comment on your pull request:

> I have read the CLA Document and I hereby sign the CLA

### Code Dweller Ecosystem (planned, post-v1)

A paid, curated Ecosystem catalog (Skills, Plugins, MCP integrations, and free-model configurations) is planned after v1. Code Dweller itself will always be open source and fully functional without it. You never need the subscription, or the maintainer's permission, to install any MCP server, Skill, or Plugin yourself.

**What a subscription provides:** access to a hand-picked, maintained collection of Code Dweller-compatible Skills, Plugins, MCP integrations, and free-model configurations, with simplified installation, compatibility testing, and catalog updates when upstream models or services change.

**Why it costs money:** maintaining the catalog means testing against provider APIs and frontier-model subscriptions, plus the ongoing development, hardware, and infrastructure behind Code Dweller. The subscription is what makes that sustainable for a solo developer.

**What it funds:** subscription revenue supports the continued development of Code Dweller as a whole, not only the catalog. Improvements to the core application remain open source and available to every user, subscriber or not.

## Repository map

```text
.
├── src/                         React desktop UI, stores, IPC, and view models
├── src-tauri/src/               Rust runtime, permission boundaries, tools, and agent runs
│   └── flint/                   First-party agent shell
├── tests/                       Bun contract and regression tests
├── the_cave/                    Agent artifact workspace, created in the
│                                project root the first time the app runs
├── assets/readme/          Existing brand assets, screenshot, and video tour
└── scripts/                     Application build, test, and release tooling
```

## Design principles

1. **Model output is a proposal, not authority.** Parse it, normalize it, gate it, and preserve what happened.
2. **State should have one owner.** Sessions, agent runs, workspaces, and execution history should not tell different stories.
3. **Errors are part of the agent protocol.** A structured correction loop beats silent fallback and fake success.
4. **Local and frontier are routing choices.** The rest of the product should not care where intelligence came from.
5. **Evidence beats vibes.** Completion means the requested outcome is visible and reviewable.

---

<p align="center">
  <img src="assets/readme/code-dweller-wordmark.png" alt="Code Dweller" width="560" /><br />
  <strong>Your models can already talk.</strong><br />
  Code Dweller gives them somewhere to live.
</p>