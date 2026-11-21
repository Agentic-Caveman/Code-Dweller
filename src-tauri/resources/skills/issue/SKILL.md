---
name: issue
description: Prepare a Code Dweller project issue using evidence and optional machine-readable metadata; never publish without explicit user review.
disable-model-invocation: true
---

# Submit a Code Dweller issue

This skill is specific to **the Code Dweller project**, not a generic GitHub
issue generator. The user may be reporting a bug or proposing a feature.

1. Understand the claim; inspect relevant Code Dweller code, logs, versions,
   command outcomes and reproduction steps only if accessible. Never invent
   tests, environment, commits, outcomes or evidence. Differentiate observed
   facts, model inference and requests.
2. Follow `docs/contribution-protocol.md` when available. Create a short
   human-readable Markdown report and the optional versioned JSON companion
   described by `code-dweller.contribution/v1`. Explicitly mark unknown
   fields null / not run. Do not put source code or raw logs in the report just
   to make the metadata look complete.
   The JSON companion is a fenced `json` block immediately after
   `<!-- code-dweller-contribution:v1 -->`. Required keys:
   `schema`, `type: "issue"`, `title`, `summary`,
   `claims: [{statement,basis}]` (basis = observed/inferred/requested),
   `expected`, `observed`, `proposedChange`,
   `affectedComponents: []`,
   `environment: {codeDwellerVersion,os,baseCommit}`,
   `reproduction: {steps: [],verified:null,outcome:null}`,
   `evidence: [{kind,summary,locator,verified}]` (kind =
   test/log/diff/trace/reference), and
   `tests: {status:"not_run",command:null,details:null}`
   (status = passed/failed/partial/not_run). Strings may be null only
   where the template explicitly shows null. `verified` flags describe
   the sender's claim, not confirmation by the maintainer.
3. Use Code Dweller's existing secret-handling mechanisms and inspect the
   draft for local usernames, home paths, token-shaped values, private data,
   proprietary content, screenshots, logs, and Git history that do not need to
   be shared. Preserve meaning after sanitization; ask the user to review.
4. Do not decide whether the idea conflicts with maintainer policies. The
   **receiving** maintainer evaluates relevance, correctness and acceptance.
5. Provide the **exact final title, body, attachment manifest and GitHub
   destination** for the user to review. If the official target repository is
   not known, say so; do not invent an organization or repository.
6. Do not post automatically. When the user wants to publish, direct them
   to `/publish-issue` in the desktop composer, where they paste the
   reviewed title, body and exact GitHub owner/repository destination.
   The publishing UI does not automatically import this draft.
   Publication requires the user's explicit approval and a second native
   confirmation; general Ask/Autonomous/FAFO permissions do not replace this.

GitHub's ordinary issue form remains a valid alternative, with or without this
protocol. Structured issues are easier for a compatible receiver to parse,
not more likely to be accepted.
