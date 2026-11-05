# Windows execution release gate

Code Dweller must not be publicly released solely because unit tests compile,
the latest runtime bug was patched, or the experimental debug app appears to
work. Release acceptance requires a clean candidate commit, real Windows
processes, and an explicitly passing artifact verification.

## Run

From the **dev/source** checkout on a native Windows x64/MSVC build host:

```powershell
bun run release:gate -- --list
bun run release:gate -- --check
bun run release:gate
```

`--list` prints the complete stages. `--check` performs source/prerequisite
checks and discovers/compiles the release smoke tests without launching
subprocess acceptance or packaging. The full command runs the entire gate.
Neither partial mode produces release approval.

The source tree must first be **committed and clean**. Every candidate is
identified by its full 40-character Git SHA; the build additionally receives a
one-time build ID. The binary's `--cdw-build-info <file>` probe proves the
compiled commit, build ID and version. The same identity is present in the
bootstrap summary and boot logs.

This gate is intended for a dedicated, prepared Windows release machine or VM,
not a routine development workstation. Prerequisites include Bun, Cargo/MSVC
Rust, Git for Windows with Git Bash, the internal Flint oracle corpus, and a
working dedicated sandbox identity where that execution mode is supported.
Missing prerequisites **fail**, rather than skipping real-host checks.

## Mandatory checks

The orchestrator is `scripts/release-gate.mjs` (also exposed through
`package.json`). It requires:

1. Complete frontend Bun/Vitest test suite and standard Rust tests.
   Before those suites, query the Hugging Face file trees of all fifteen
   bundled MCC Explorer picks using `scripts/verify-curated-gguf.mjs` and
   require genuine weight GGUFs, including every shard in at least one full
   quantization. Check the actual GGUF-header architecture against the pinned
   v0.6.0 runtime parser and reject gated or unknown repositories. The full
   public gate also checks live per-lane published llama.cpp manifests, rather
   than trusting a local developer CUDA binary. A recognized parser is **not**
   proof of model inference; see MCC_GGUF_RUNTIME_COMPATIBILITY.md.
2. Every `windows_release_smoke_` Rust test, with nonzero discovery and **zero
   ignored or skipped** results. These exercise actual Windows strict-token
   process launch in Host/no-containment and dedicated-user modes, public
   Git HTTPS, and Main/shared-worker authority/permit recovery.
3. All three large Flint language/shell differential acceptance banks against
   Git Bash; a public PASS does not permit disabling them.
4. A fresh Windows installer build, its release executable's embedded source
   identity, and actual Windows PE/installable bundle artifacts.
5. `scripts/windows-release-ui-smoke.mjs`, which starts the actual **bundled
   release executable** under unique disposable app-data and source roots,
   connects to its real WebView2, and performs Tauri IPC, a real Ask-mode
   permission prompt, broker approval via the registered Tauri IPC, and a
   resumed native file-read tool call. It explicitly rejects connecting to
   Vite or a stale dev app. This proves the IPC approval/resume seam, **not**
   the physical modal mouse-click or native Flint subprocess approval seam.
6. Post-build unchanged Git HEAD and clean worktree, SHA-256 hashes of the
   executable and fresh MSI/NSIS installers. Successful runs produce
   `src-tauri/target/release/bundle/release-gate.json`; failed runs must not
   leave a valid report from a previous build.

Each subprocess test uses a disposable workspace and pinned executable identity.
The Git HTTPS smoke runs an anonymous public remote with TLS certificate
verification enabled; it does not use secrets or alter the user's existing
Git repositories.

## Failure interpretation

**Any failure is NO-GO.** In particular, a stale/conflicting workspace permit,
unexpected permission refusal after approval, a restricted-token TLS failure,
unavailable provisioned Windows identity, a tool that never resumes, a missing
WebView2 target, wrong build SHA, or a stale installer is a release blocker.
Do not turn off the relevant security check to make the test pass. Repair the
actual launch path, keep the failing test, and rerun the gate.

The first introduced strict-host smoke run on October 9, 2026 produced three
passes (Host native identity, Host Git HTTPS, and Main/shared-worker authority)
and one **failure** (dedicated-user identity). The canonical account
reconciliation reported a missing previously tracked shared-toolchain root:
`E:\experimental\.codedweller\config\flint-bin`. That is a genuine
environment/authority-repair blocker, not a green or skipped test. Resolve it
through the supported execution-setup repair workflow; do not manually delete
durable ACL/security records just to satisfy the test.

## Scope and remaining public-launch criteria

This is the **first executable runtime release gate**, not proof that every user
workflow is complete. It does not yet automate human approval clicking in an
installed MSI/NSIS build, repeated fresh-install + upgrade tests under distinct
Windows user profiles, every Git commit/push workflow, real browser popup/PDF
research, or every optional MCP/media integration. These remain separate
public-launch acceptance tasks. A passing runtime gate is necessary but **not
sufficient** to announce general availability.

Before a public launch, perform three consecutive successful runs of the
installed-app agent workflow (permission prompt → user approval → Flint process
resume → output/diff → follow-up command), plus fresh-install and upgrade
checks. Any intermittent refusal or hang resets that streak to zero.
