---
name: pr
description: Prepare a Code Dweller pull request with reproducible evidence and optional versioned machine-readable metadata.
disable-model-invocation: true
---

# Submit a Code Dweller pull request

Only for contributions **to the Code Dweller project**. Do not treat this as
an arbitrary-repository PR protocol.

1. Inspect the actual changes, source/head/base revisions, relevant tests
   and recorded tool evidence available in the workspace. Explain what
   changed, why, its limits, and what actually passed or failed. Never
   fabricate tests, references or reproducibility.
2. Use `docs/contribution-protocol.md` if available: prepare human Markdown
   followed by optional `code-dweller.contribution/v1` JSON with
   `type: "pull_request"`. Explicitly mark unknown values and distinguish
   sender claims from independently verified evidence.
   Put the JSON in a fenced `json` block immediately after
   `<!-- code-dweller-contribution:v1 -->`. Required fields:
   `schema`, `type`, `title`, `summary`,
   `claims: [{statement,basis}]` (basis = observed/inferred/requested),
   `expected`, `observed`, `proposedChange`,
   `affectedComponents: []`,
   `environment: {codeDwellerVersion,os,baseCommit}`,
   `reproduction: {steps: [],verified:null,outcome:null}`,
   `evidence: [{kind,summary,locator,verified}]` (kind =
   test/log/diff/trace/reference), and
   `tests: {status:"not_run",command:null,details:null}`
   (status = passed/failed/partial/not_run). Preserve verified evidence
   from actual commands; do not invent it or elevate contributor claims
   into maintainer-attested facts.
3. Do not prevent the user from submitting merely because a maintainer may
   reject the idea. That semantic decision belongs to the receiving side.
4. Screen the description, attachments and diff context using Code Dweller's
   secret protections; redact unnecessary usernames, paths, keys, private
   logs, screenshots, proprietary excerpts and other sensitive material.
5. Show the exact GitHub repository, source/head/base commits, PR title,
   description, JSON and attachment manifest before publishing. Changes to
   the payload or target require renewed human review and approval.
6. Use Code Dweller's existing Commit / Push / PR workflow for Git actions.
   The PR description must be pasted into the dialog's description field;
   it is **not** imported automatically from this skill. The dialog displays
   title, body, destination and branches for exact review before enabling
   publication. Do not use generic session permission to bypass a human's
   explicit publishing approval.
7. Explain the Code Dweller Contributor License Agreement (CLA) process when
   preparing a PR: GitHub checks contributors **after** the PR is published.
   An unsigned contributor may open a PR; the GitHub CLA bot requests a
   one-time acceptance comment, and the CLA check must pass before merge.
   Contributors who already signed the current CLA version do not sign again.
   Refer contributors to `CLA.md` and `CONTRIBUTING.md` in the destination
   repository. Do **not** sign on a contributor's behalf, automatically post
   the legally binding acceptance comment, or treat `/pr` as a signing flow.

Ordinary GitHub PRs from any tool remain accepted into the same maintainer
review process; the format is a fast path, not an admission requirement.
