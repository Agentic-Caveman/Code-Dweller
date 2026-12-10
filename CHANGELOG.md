# Changelog

## 1.0.3

### Local inference and Model Control Center

- Updated the custom CUDA llama.cpp runtime to upstream v1.1.1 with CUDA 13.5. Improved support for newer model architectures, including Qwen4, HY V4 Flash and DeepSeek V4.1 Flash, subject to the installed runtime's advertised capabilities and available hardware resources.
- Added a dedicated Adaptive GPU + RAM Placement mode with explicit RAM offload policies. Adaptive GPU Placement still prioritizes GPU residency and offers recovery choices when a verified placement cannot be found.
- Added an optional minimum context size for Recommended calibration. Placement search respects the requested floor without silently reducing KV-cache precision, excludes proven infeasible allocations and reuses qualified placement evidence.
- Added independent Engram / PLE lookup-table placement in RAM or on SSD, plus configurable hybrid RAM and GPU lookup caches on supported architectures. Improved accounting for mapped weights, lookup tables, external MTP drafts and vision models, including models requiring memory-mapped weights.
- Improved calibration and load recovery, native placement discovery, memory reporting, and calibration continuity when navigating MCC. Detached MTP draft files are classified by their tensors; runtime checks no longer block the UI thread.

### Flint shell, execution and provider compatibility

- Expanded Bash-compatible parameter and word expansion, redirection handling, stream processing, command lookup, filesystem operations, and common builtin behavior. Preserved transactional file protection and containment; unsupported shell forms and intentional compatibility differences remain explicitly bounded.
- Improved native subprocess environment and working-directory handling, typed filesystem errors, redirection identity checks, and Windows path handling.
- Fixed optional tool arguments being made required by Responses API schema normalization. Preserved protocol-specific tool schema handling and structured secret-related diagnostic codes.

### Chat, workspaces and integrations

- Fixed session and workspace ownership during navigation, including Just Chatting, and preserved exact turn review diffs and file-body loading.
- Separated user-initiated file and directory citation navigation from agent filesystem authority. Improved chat timeline clearance when the composer expands, and background-task labels and expandable command evidence.
- Moved extension validation and messaging scans off the UI thread. Improved long Windows path handling and workspace filesystem identity checks, including ancestor reparse-point validation for containment-sensitive operations.

### Updates, security and verification

- Source builds now receive manual release-update notices instead of an in-app installer. Rebuilding at the published version or a newer version clears the notice, even when local commits are retained. Official release builds continue to offer signed updates with user approval.
- Made tool autonomy authority backend-owned and hardened workspace authorization and live IPC verification. Contributor acceptance is checked against the authenticated pull-request submitter.
- Added fast development, public PR, and extended verification commands while retaining the production release gate. Reduced redundant test work, repaired stale test evidence, corrected conditional compilation of internal oracle helpers, and made required MSYS verification prerequisites reproducible from source.

### Local runtime update

The CUDA runtime is distributed separately from the application installer. If you use local CUDA inference, open Model Control Center > Integrations > Local Runtime & Engines and install the offered runtime update before using the new placement capabilities. The other runtime lanes retain their existing versions. If your runtime is already current, or you do not use local inference, no runtime update is necessary.

## 1.0.2

- Improved local GPU placement, context calibration, model loading and recovery.
- Added a live llama-server monitor in Model Control Center with native prefill and decode timings and console output.
- Added integration of existing local plugin folders without duplicating their files, improved plugin compatibility and MCP startup diagnostics.
- Improved worker lifecycle handling, tool execution and Git repository compatibility.

### Local runtime update

This release introduces an updated CUDA llama.cpp runtime (custom b12815). If you have a local CUDA runtime installed, check for its update in Model Control Center > Integrations > Local Runtime & Engines and install the offered update before loading local models. The runtime has its own updater and is not replaced by the application installer. No runtime update is needed if your installed runtime is current; users who do not use local inference can ignore this recommendation.
