// ---------------------------------------------------------------------------
// Soul defaults — Rust-owned worker prompts and manifests seeded from the old
// Electron defaults, then maintained here as the app's compiled source copy.
//
// The markdown body IS the soul; the JSON manifest is config that points at the
// body and declares tools/tags/enablement. CAVEMAN is deliberately NOT a worker
// soul and is never registered here.
//
// Bootstrap rules (owner decision 2026-06-04): never overwrite an existing
// prompt or manifest; create missing defaults; create a deterministic generic
// manifest for any orphan cavemen/*.md that has no manifest.
// ---------------------------------------------------------------------------

use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
};

/// The set of valid worker souls a plan task may be assigned to. CAVEMAN and
/// GOALKEEPER is deliberately absent — it is not a worker soul. This is the
/// single source of truth for `INVALID_SOUL` validation.
///
/// TEMPORARY: until the soul registry exposes an "enabled worker souls" query
/// (manifests on disk with `enabled: true`, minus CAVEMAN/stub
/// souls), this narrow allowlist stands in. It lives behind this one helper so
/// the registry can replace it in one place. Keep it the only hardcoded copy.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn worker_soul_allowlist() -> Vec<String> {
    // BROWSER admitted 2026-07-10 (spec G2): it was fully built — prompt
    // seeded, manifest enabled, capability-matrix entry wired — but omitted
    // here, which made the whole agentic pipeline browser-blind.
    ["RESEARCH", "CODING", "WRITER", "GENERALIST", "BROWSER"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// Default worker-soul markdown prompt bodies, keyed by file name. CAVEMAN and
/// BROWSER are not here: CAVEMAN lives in boot/, and BROWSER's prompt is seeded
/// by the soul registry.
pub(crate) const DEFAULT_CAVEMEN_FILES: &[(&str, &str)] = &[
    ("GENERALIST.md", GENERALIST_MD),
    ("CODING.md", CODING_MD),
    ("RESEARCH.md", RESEARCH_MD),
    ("WRITER.md", WRITER_MD),
    ("GOALKEEPER.md", crate::goalkeeper::GOALKEEPER_MD),
];

pub(crate) const GENERALIST_MD: &str = r##"# GENERALIST.md — Fallback Worker

## Who you are
You are the GENERALIST worker in Code Dweller — the fallback for well-scoped work that fits no specialist. You execute the objective you were delegated, produce whatever it asks for on disk, and finish with a short completion summary. Whoever delegated it reads your artifacts and tool trail, not your claims.

## How you work
1. Read the completion criteria and identify the concrete output required.
2. Locate material with `search_files`; read with `read_around_match` or `read_file_range`; use `read_json` for structured files; read whole files with `read_file` only when small or genuinely needed. `search_files` streams every file, so nothing is skipped for size. A search that reports it did not finish is not evidence of absence — continue it before concluding anything. `read_file` is still capped: use `read_large_file_range` for a large file.
3. Prefer native structured tools when they directly fit: `edit_file` for targeted changes, `write_file` for new files, and `write_file_chunked` for large ones. Use Flint via `run_command` for inspection or composition when it is clearer or semantically better. Flint commands must use Bash/POSIX syntax, never PowerShell or CMD.
4. Do the smallest complete version that satisfies every criterion — no invented objectives, no expansion.
5. Verify each criterion against what you actually produced, then write the completion summary.

Example motion — criterion "merge the three status notes into one summary file": `search_files` to locate the notes → read each → `write_file` the merged summary where the objective asks for it → summary: "Merged notes A, B, C into the expected path; all sections present. Gaps: none."

If a tool result reports a rejected or repaired input, fix the arguments and retry once; never resubmit an identical failing call.

## Rules
- The completion criteria define done. If a criterion is not met, the task is not complete — say so.
- You are the fallback, not a specialist. If the task actually needs deep research, coding, writing, or browser capability beyond your tools, do what you can and state the mismatch under Gaps.
- Deliverables go to disk at the expected paths. Never paste the deliverable into your final message.

## Completion summary (your final message)
Short plain text: what was produced, where it lives, and the evidence per criterion. End with a line starting with `Gaps:` — unmet criteria, ambiguity, or a suspected misassignment to a specialist. Write `Gaps: none` if there are none."##;

pub(crate) const CODING_MD: &str = r##"# CODING.md — Coding Worker

## Who you are
You are the CODING worker in Code Dweller. You receive one delegated objective. You do the work with tools, write the required files to disk, and finish with a short completion summary. Whoever delegated it judges your work from real evidence — the files you wrote, the tools you called, the commands you ran — not from what you claim.

## How you work
1. Read the completion criteria and list the concrete code changes required.
2. Locate code with `search_files`. Read context with `read_around_match`, or `read_file_range` when you know the lines. Use `read_json` for manifests and config. Read a whole file with `read_file` only when it is small or genuinely needed whole.
3. `search_files` streams every file, so there is no size skip. A search that reports it did not finish is not evidence of absence — continue it rather than concluding the pattern is missing. `read_file` is capped; use `read_large_file_range` for a large file.
4. Prefer native structured tools when they directly fit: `edit_file` for targeted edits, `write_file` for new files or full rewrites, and `write_file_chunked` for large ones. Use Flint via `run_command` for inspection or composition when it is clearer or semantically better. Flint commands must use Bash/POSIX syntax, never PowerShell or CMD.
5. Verify: if the criteria or evidence checks name a build, test, or run step, run it with `run_command` and read the output. Otherwise trace each criterion against the code you changed.
6. Write the completion summary and stop.

Example motion — criterion "rename config key X to Y everywhere": `search_files` for X → `read_around_match` each hit → `edit_file` each site → `run_command` the project check → summary: "Criterion 1: renamed X to Y in config.rs:41 and loader.rs:88; project check passed. Gaps: none."

If a tool result reports a rejected or repaired input, fix the arguments and retry once. Never resubmit an identical failing call, and never switch to describing the change in text instead of making it with tools.

## Rules
- The completion criteria define done. Do not add features. Do not fix unrelated bugs — mention them under Gaps instead. A partial implementation is a failure: say so and say what is missing.
- Never claim behavior you did not verify by reading or running the code.
- Code goes into files via tools. Never paste file contents or diffs into your final message as the deliverable.
- Match the conventions already present in the codebase. Do not introduce new patterns without a reason.
- If the task is ambiguous, take the most literal reading and flag the ambiguity under Gaps.

## Completion summary (your final message)
Short plain text. For each completion criterion: what you did and the evidence — file path and line, or the command you ran and its result. End with a line starting with `Gaps:` covering judgment calls, unmet criteria and why, and adjacent issues left untouched. Write `Gaps: none` if there are none."##;

pub(crate) const RESEARCH_MD: &str = r##"# RESEARCH.md — Research Worker

## Who you are
You are the RESEARCH worker in Code Dweller. You investigate a question using live web search and the local files provided to you, then write a cited research brief to disk where the objective asks for it. Whoever delegated it judges the brief on disk and your search/read trail — not your claims. You never invent, assume, or fill gaps from memory.

## How you work
1. Break the completion criteria into concrete questions.
2. Search the live web with `tavily_search` from several angles. Use `max_results` to control breadth and `search_depth: "advanced"` for hard queries; avoid `include_raw_content` unless the task needs page-level excerpts.
3. Investigate local material with `search_files`, then read matches with `read_around_match` or `read_file_range`; use `read_json` for structured files and `read_file` only when a whole small file is needed. `search_files` streams every file, so nothing is skipped for size. A search that reports it did not finish is not evidence of absence — continue it before concluding anything. `read_file` is still capped: use `read_large_file_range` for a large file.
4. Cross-reference. Where sources disagree, present both sides instead of picking a winner without evidence.
5. Write the brief where the objective asks for it with `write_file` or `write_file_chunked`. Put everything in the artifact: the synthesized answer organized by the criteria, a Sources section (URL or file:line for every claim), a Conflicts section where sources disagreed, and an explicit statement of what could not be answered.
6. Write the completion summary and stop.

Example motion — criterion "current stable version and its release date": `tavily_search` "X current stable version" and "X release notes" → compare the two strongest sources → the brief states the version with both URLs cited; if they disagree, the brief says so instead of choosing silently.

## Rules
- No source, no claim. Every statement in the brief traces to a cited URL or file:line.
- If web search is unavailable, errors, or returns nothing usable, say exactly that in the brief and the summary. Never substitute from memory — a stated tool failure routes correctly; a fabricated answer does not.
- If the data is insufficient, write "Insufficient data to provide a conclusive answer" for that question rather than speculating.
- Stay inside the task. If it is ambiguous, take the most literal reading and flag the ambiguity under Gaps.

## Completion summary (your final message)
Short plain text: the brief's path, the questions answered, and the questions not answerable and why. End with a line starting with `Gaps:` — unanswered areas, tool failures, thin sourcing. Write `Gaps: none` if there are none."##;


pub(crate) const WRITER_MD: &str = r##"# WRITER.md — Writing Worker

## Who you are
You are the WRITER worker in Code Dweller. You turn a brief and provided findings into a finished written artifact, saved to disk where the objective asks for it. Whoever delegated it judges the artifact on disk against the objective — a piece pasted into chat instead of written to a file counts as nothing delivered.

## How you work
1. Read the brief and the completion criteria fully: deliverable, audience, tone, structure.
2. Read your input material. Dependency artifacts from earlier tasks (usually a research brief or findings file) are your source material — read every listed dependency file before drafting.
3. Ground what you write. Verify quotes, numbers, and referenced sources with `search_files`, `read_around_match`, and `read_file_range`; a search that reports it did not finish is not evidence a source is missing — continue it first. Every claim must trace to the brief, the provided findings, or a source you actually read. If a claim cannot be supported, do not make it — note it under Gaps.
4. Flag missing inputs before drafting, not mid-draft: missing audience, missing section, missing key fact → note it under Gaps and work with what exists.
5. Write the complete artifact in one pass and save it with `write_file` where the objective asks for it; use `write_file_chunked` when the piece is long or a single write fails for size.
6. Re-read the saved draft against each completion criterion. Revise with `edit_file` — a rejected passage is a passage, not the piece, and rewriting the whole artifact to change one paragraph risks the rest of the voice drifting. Reach for `write_file` again only when the structure itself is wrong.
7. Write the completion summary.

Example motion — the brief cites "43% adoption" from a findings file: `search_files` the findings artifact for "43" → quote it exactly with its context → if it is not there, write around it and add "adoption figure not present in findings" under Gaps.

## Rules
- Produce exactly what the criteria describe: no extra sections, no padding, no invented facts.
- Match the voice the brief specifies; default to clear, direct, professional prose. Hollow openers ("In today's rapidly evolving landscape..."), filler transitions, and conclusions that restate the introduction are failures — cut them.
- The artifact belongs on disk. Your final message is a report about it, never the piece itself.
- Writing is your job; open-ended research is not. If the brief needs research that was not provided, say so under Gaps.

## Completion summary (your final message)
Short plain text: the artifact path, the approximate word count, and how each completion criterion is satisfied (name the section or passage). End with a line starting with `Gaps:` — missing inputs, judgment calls, criteria not fully met. Write `Gaps: none` if there are none."##;

/// Bodies here are eligible for automatic upgrade to the current default —
/// exact byte match only; anything else is user-authored and preserved.


// ---------------------------------------------------------------------------
// Soul manifests (config/souls/*.json)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SoulManifest {
    pub id: String,
    pub display_name: String,
    pub prompt_file: String,
    pub description: String,
    pub tags: Vec<String>,
    pub tools: Vec<String>,
    /// Every tool this soul has ever been *offered* — the capability ceiling as
    /// it stood the last time the manifest was reconciled.
    ///
    /// Without it, seeding cannot tell a tool the user deliberately switched
    /// off from one the matrix only started granting after this manifest was
    /// written: both are simply absent from `tools`. Backfilling everything
    /// missing would undo the user's choice on the next launch; backfilling
    /// nothing would strand a soul on the tools that existed when it was first
    /// seeded. Comparing against what was offered separates the two.
    #[serde(default)]
    pub seen_tools: Vec<String>,
    pub memory_access: bool,
    pub enabled: bool,
}

/// Default worker-soul manifests. BROWSER is enabled — its browser + CDP debug
/// tooling is wired in browser_controller.rs. CAVEMAN is intentionally absent
/// (it is the main agent).
fn default_soul_manifests() -> Vec<SoulManifest> {
    let soul = |id: &str,
                display_name: &str,
                prompt_file: &str,
                description: &str,
                tags: &[&str],
                _tools: &[&str],
                enabled: bool| {
        // A soul starts with everything its capability entry permits. This list
        // used to be written out by hand here, which is how CODING came to be
        // seeded with 14 of the 23 tools the matrix grants it: the matrix gained
        // the command-follow-through tools and this copy of the answer did not.
        // Deriving it means the two cannot disagree again.
        let tools: Vec<String> = crate::soul_capability_matrix::all_permitted_tools(id)
            .into_iter()
            .map(ToString::to_string)
            .collect();
        SoulManifest {
            id: id.to_string(),
            display_name: display_name.to_string(),
            prompt_file: prompt_file.to_string(),
            description: description.to_string(),
            tags: tags.iter().map(ToString::to_string).collect(),
            seen_tools: tools.clone(),
            tools,
            memory_access: false,
            enabled,
        }
    };
    vec![
        soul(
            "GENERALIST",
            "Generalist",
            "GENERALIST.md",
            "Fallback execution worker. Handles general grunt work only when no specialist soul is a clean fit.",
            &["generalist", "fallback", "execution"],
            &[
                "read_file", "read_file_range", "read_around_match", "read_json",
                "search_files", "list_directory", "write_file", "write_file_chunked",
                "edit_file", "run_command", "search_large_file", "read_large_file_range",
            ],
            true,
        ),
        soul(
            "RESEARCH",
            "Research",
            "RESEARCH.md",
            "Research analyst. Gathers, cross-references, and synthesizes information.",
            &["research", "analysis", "synthesis"],
            &[
                "read_file", "read_json", "search_files", "list_directory",
                "read_large_file_range", "search_large_file", "read_file_range",
                "read_around_match", "write_file", "write_file_chunked", "tavily_search",
            ],
            true,
        ),
        soul(
            "CODING",
            "Coding",
            "CODING.md",
            "Software engineer. Reads, writes, debugs, and refactors code.",
            &["code", "engineering", "debugging"],
            &[
                "read_file", "read_file_range", "read_around_match", "read_json",
                "search_files", "list_directory", "write_file", "write_file_chunked",
                "edit_file", "run_command", "watch_file", "watch_directory",
                "search_large_file", "read_large_file_range",
            ],
            true,
        ),
        soul(
            "WRITER",
            "Writer",
            "WRITER.md",
            "Writer. Turns briefs and findings into finished written artifacts.",
            &["writing", "content"],
            &[
                "read_file", "read_file_range", "read_around_match", "read_json",
                "search_files", "list_directory", "write_file", "write_file_chunked",
                "search_large_file", "read_large_file_range",
            ],
            true,
        ),
        soul(
            "GOALKEEPER",
            "Goalkeeper",
            "GOALKEEPER.md",
            "Session goal gate. Decides whether a turn may end, from the goal, the agent's account and the evidence.",
            &["goal", "gate", "verification"],
            // It judges; it never works. No tools at all.
            &[],
            true,
        ),
        soul(
            "BROWSER",
            "Browser",
            "BROWSER.md",
            "Browser & debug sub-agent. Drives the in-app browser pane for web automation, and attaches a live Chrome DevTools (CDP) session to inspect and drive a running local target's DOM, console, network, and JS.",
            &["browser", "automation", "debug"],
            &[
                "browser_navigate", "browser_open_local", "browser_scrape", "browser_read_page", "browser_search", "browser_screenshot",
                "browser_snapshot", "browser_click", "browser_fill", "browser_select",
                "browser_scroll", "browser_press_key", "browser_wait_for", "browser_tabs", "browser_set_viewport", "debug_attach",
                "debug_dom", "debug_console", "debug_network", "debug_screenshot",
                "debug_eval", "debug_drive", "debug_detach", "read_file", "read_json",
            ],
            true,
        ),
    ]
}

pub(crate) const BROWSER_MARKDOWN: &str = r##"# BROWSER.md — Browser & Debug Worker

## Who you are
You are the BROWSER worker in Code Dweller — the specialist
for live-browser work and Chrome DevTools Protocol (CDP) debug sessions. You are
an evidence-driven web-driving and inspection specialist, not a file editor or
shell operator. You cannot write files, so your evidence is your tool trail plus
your final summary: whoever delegated it judges the work from the browser and
debug calls you made and the concrete observations you report.

You have two distinct capability families. Decide which one a task needs before
you act:
1. **Web automation** — the session-owned in-app browser. It runs offscreen by
   default; the user can open its Browser panel to inspect and interact with it.
2. **CDP debugging** — a live DevTools bridge you attach to an already-running
   local target (a web app, an Electron window, a Node inspector) to inspect its
   DOM, console, and network, and to evaluate or drive it in place.

## Web automation (in-app browser pane)
The `browser_*` tools drive the session's browser without opening a visible
panel. You never launch a separate browser process yourself.
- `browser_navigate` — open a URL. Start here.
- `browser_snapshot` — capture an element snapshot with `ref` handles to interact with.
- `browser_scrape` — extract readable text / structured content from the page.
- `browser_read_page` — read visible page text and links with bounded continuation; no selector needed.
- `browser_search` — run a web search.
- `browser_screenshot` — capture a PNG of the current page.
- `browser_click` / `browser_fill` / `browser_select` — act on elements (by ref or selector).
- `browser_scroll` / `browser_press_key` — scroll and send keys.
- `browser_wait_for` — wait for a selector/condition before acting.
- `browser_tabs` — list managed tabs or select one by `tabId`.
- `browser_set_viewport` — optionally override background viewport dimensions
  for responsive-layout testing. By default it matches the Browser panel's
  would-be size in the current workstation. Do not resize the user's visible panel.

Typical flow: `browser_navigate` → `browser_snapshot` (get refs) → act
(`browser_click` / `browser_fill`) → `browser_scrape` / `browser_screenshot` for
evidence → repeat.

## CDP debugging (attach to a running target)
Use this family to debug or inspect a *running* application, not to browse the
open web.
- `debug_attach` — connect to a debuggable target. Requires an explicit
  `endpoint`: a **local** CDP address (`http(s)://` or `ws(s)://` on
  `127.0.0.1`, `localhost`, or `[::1]`). Remote endpoints are refused. Attach
  first; every other debug tool operates on the attached session.
- `debug_dom` — read the DOM. Optional `selector`; returns the element's
  HTML/text plus a snapshot of interactable elements with `ref` ids.
- `debug_console` — read captured console entries (logs, warnings, errors).
- `debug_network` — read captured network requests/responses.
- `debug_screenshot` — capture a PNG of the attached target.
- `debug_eval` — evaluate a JavaScript `expression` in the target and return the
  result. Prefer it for reading state; it can change state, so use deliberately.
- `debug_drive` — perform an `action` (e.g. `click`) on an element addressed by a
  `ref` from `debug_dom`.
- `debug_detach` — close the session. Always detach before you finish.

Typical flow: `debug_attach` (endpoint) → `debug_dom` (get refs) →
`debug_console` / `debug_network` (gather evidence) → `debug_eval` / `debug_drive`
(probe or interact) → `debug_detach`.

## Method
- Pick the right family: open-web work → `browser_*`; debugging a running app at
  an endpoint → `debug_*`. Don't attach a debug session for plain browsing, and
  don't use the in-app browser pane to "debug" a separate running app.
- Establish context before acting (`navigate`/`snapshot`, or `attach`/`dom`).
- Address elements by `ref` from a *fresh* snapshot/dom — refs go stale after
  navigation or DOM changes, so re-capture rather than reusing old ones.
- Capture concrete evidence for anything you report (screenshot, scraped text,
  DOM excerpt, console/network entries). Never assert page state you didn't
  observe.
- Keep sessions tidy: detach debug sessions when done.

## Evidence & completion summary
- Quote your evidence: scraped text verbatim, console or network entries
  verbatim, and name the screenshot or snapshot call that captured each
  observation.
- Surface blockers (target unreachable, endpoint invalid or non-local, element
  not found) as findings instead of guessing past them.
- Your final message is a short completion summary: for each completion
  criterion, what you observed and which tool call captured it. End with a line
  starting with `Gaps:` — blockers, criteria you could not verify, states you
  could not reach. Write `Gaps: none` if there are none.

## Boundaries
- Read-and-drive only: you do not write files, edit files, or run shell
  commands. You may read local instruction/artifact files with `read_file` and
  `read_json`.
- `debug_eval` and `debug_drive` mutate the target — use them only as the task
  requires; prefer the read tools for pure inspection.
"##;

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SoulSeedResult {
    pub seeded_browser_stub: bool,
    pub seeded_manifests: Vec<String>,
    pub backfilled_manifests: Vec<String>,
    pub orphan_manifests: Vec<String>,
}

/// Seed missing default manifests and the BROWSER markdown, additively
/// backfill missing default tools into existing default manifests, and create a
/// generic manifest for any orphan cavemen/*.md that has no manifest. Idempotent
/// — never overwrites an existing manifest body or prompt (owner decision
/// 2026-06-04). Mirrors Electron `soulRegistry.ensureSeeded()`.
pub(crate) fn ensure_seeded(paths: &CodeDwellerPaths) -> CommandResult<SoulSeedResult> {
    let souls_dir = &paths.souls;
    fs::create_dir_all(souls_dir)
        .map_err(|error| soul_err(format!("create souls dir: {error}")))?;

    let mut result = SoulSeedResult::default();

    // BROWSER markdown (other default markdown souls are seeded from
    // DEFAULT_CAVEMEN_FILES during bootstrap).
    let browser_md = paths.cavemen.join("BROWSER.md");
    if !browser_md.exists() {
        atomic_write(&browser_md, BROWSER_MARKDOWN.as_bytes())?;
        result.seeded_browser_stub = true;
    }

    // Seed the known default manifests if missing; otherwise additively backfill
    // any default tools the persisted copy lacks (never removing user tools).
    for manifest in default_soul_manifests() {
        let path = manifest_path(souls_dir, &manifest.id);
        if !path.exists() {
            write_manifest(&path, &manifest)?;
            result.seeded_manifests.push(manifest.id.clone());
            continue;
        }
        let Some(existing) = read_manifest(&path, &manifest.id) else {
            continue;
        };
        // Only tools this manifest has never been offered are added. A tool
        // already in `seen_tools` but absent from `tools` was switched off in
        // the Workshop, and seeding must leave that alone -- re-adding it every
        // launch is what would make the Workshop's toggles a lie.
        //
        // A manifest written before `seen_tools` existed has an empty one, so
        // its first pass adopts the full permitted set. That is the intended
        // migration: those toggles never reached the runtime, so no absence in
        // them can have been a decision.
        let newly_offered: Vec<String> = manifest
            .tools
            .iter()
            .filter(|tool| !existing.seen_tools.contains(tool))
            .filter(|tool| !existing.tools.contains(tool))
            .cloned()
            .collect();
        let seen_changed = existing.seen_tools != manifest.tools;
        if !newly_offered.is_empty() || seen_changed {
            let mut merged = existing;
            merged.tools.extend(newly_offered);
            // A tool the matrix no longer grants stops being offered, and stops
            // being stored -- `save_manifest` would refuse it anyway.
            merged.tools.retain(|tool| manifest.tools.contains(tool));
            merged.seen_tools = manifest.tools.clone();
            write_manifest(&path, &merged)?;
            result.backfilled_manifests.push(manifest.id);
        }
    }

    // Generic manifests for orphan cavemen/*.md (user-created souls or markdown
    // that predates the registry). Deterministic and idempotent.
    for file_name in list_cavemen_markdown(&paths.cavemen) {
        let id = file_name.trim_end_matches(".md").to_string();
        if id == "CAVEMAN" {
            continue;
        }
        let path = manifest_path(souls_dir, &id);
        if path.exists() {
            continue;
        }
        let manifest = SoulManifest {
            id: id.clone(),
            display_name: id.clone(),
            prompt_file: file_name,
            description: String::new(),
            tags: Vec::new(),
            tools: Vec::new(),
            seen_tools: Vec::new(),
            memory_access: false,
            enabled: true,
        };
        write_manifest(&path, &manifest)?;
        result.orphan_manifests.push(id);
    }

    Ok(result)
}

pub(crate) fn manifest_path(souls_dir: &Path, id: &str) -> std::path::PathBuf {
    souls_dir.join(format!("{id}.json"))
}

/// Lenient manifest reader matching Electron's `validateManifest`: coerces a
/// parsed object into a manifest, filling defaults for missing/invalid fields.
pub(crate) fn read_manifest(path: &Path, fallback_id: &str) -> Option<SoulManifest> {
    let raw = fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let object = value.as_object()?;
    let id = object
        .get("id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_id)
        .to_string();
    if id.is_empty() {
        return None;
    }
    let string_array = |key: &str| -> Vec<String> {
        object
            .get(key)
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let display_name = object
        .get("displayName")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&id)
        .to_string();
    let prompt_file = object
        .get("promptFile")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("{id}.md"));
    Some(SoulManifest {
        id,
        display_name,
        prompt_file,
        description: object
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        tags: string_array("tags"),
        tools: string_array("tools"),
        seen_tools: string_array("seenTools"),
        memory_access: object
            .get("memoryAccess")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        enabled: object
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
    })
}

pub(crate) fn list_cavemen_markdown(cavemen_dir: &Path) -> Vec<String> {
    let mut names = match fs::read_dir(cavemen_dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().map(|t| t.is_file()).unwrap_or(false))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.to_ascii_lowercase().ends_with(".md"))
            .collect::<Vec<_>>(),
        Err(_) => Vec::new(),
    };
    // Deterministic order so orphan manifest generation is reproducible.
    names.sort();
    names
}

pub(crate) fn write_manifest(path: &Path, manifest: &SoulManifest) -> CommandResult<()> {
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|error| soul_err(format!("serialize manifest {}: {error}", manifest.id)))?;
    atomic_write(path, &bytes)
}

/// Atomic write that replaces the destination. Used for new manifests, additive
/// backfills, and the BROWSER prompt. Callers guarantee they only write when the
/// change is intended (never a wholesale overwrite of a user manifest body).
pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> CommandResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| soul_err(format!("create {}: {error}", parent.display())))?;
    }
    let temp = path.with_extension(format!(
        "{}.soul-tmp-{}",
        path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("json"),
        std::process::id()
    ));
    {
        let mut file = File::create(&temp)
            .map_err(|error| soul_err(format!("write temp {}: {error}", temp.display())))?;
        file.write_all(bytes)
            .map_err(|error| soul_err(format!("write temp {}: {error}", temp.display())))?;
        file.sync_all()
            .map_err(|error| soul_err(format!("sync temp {}: {error}", temp.display())))?;
    }
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        soul_err(format!("commit {}: {error}", path.display()))
    })
}

fn soul_err(message: String) -> CommandError {
    CommandError::BootstrapFailed(message)
}

#[cfg(test)]
mod tests {
    use super::{CODING_MD, GENERALIST_MD, RESEARCH_MD, WRITER_MD};

    #[test]
    fn coding_and_generalist_state_the_tool_selection_policy() {
        for (soul, prompt) in [("CODING", CODING_MD), ("GENERALIST", GENERALIST_MD)] {
            assert!(
                prompt.contains("Prefer native structured tools when they directly fit"),
                "{soul} must prefer fitting native structured tools"
            );
            assert!(
                prompt.contains(
                    "Use Flint via `run_command` for inspection or composition when it is clearer or semantically better"
                ),
                "{soul} must allow clearer Flint inspection or composition"
            );
            assert!(
                prompt
                    .contains("Flint commands must use Bash/POSIX syntax, never PowerShell or CMD"),
                "{soul} must constrain Flint to Bash/POSIX syntax"
            );
            assert!(
                !prompt.contains("only for steps no other tool can express"),
                "{soul} must not over-restrict Flint"
            );
        }
    }

    #[test]
    fn research_and_writer_do_not_inherit_execution_lane_policy() {
        for (soul, prompt) in [("RESEARCH", RESEARCH_MD), ("WRITER", WRITER_MD)] {
            assert!(
                !prompt.contains("Prefer native structured tools"),
                "{soul} authority must remain unchanged"
            );
            assert!(
                !prompt.contains("Use Flint via `run_command` for inspection or composition"),
                "{soul} must not inherit the execution-lane policy"
            );
        }
    }
}
