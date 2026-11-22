# Code Dweller contribution protocol (v1)

Status: sender/receiver contract with local implementation. The native issue
publisher, optional PR body, intake script and disabled-by-default GitHub
workflow are in the development checkout. This does **not** imply production
installation, a live receiving bot, or successful hosted end-to-end tests.

## Scope and principle

This protocol is for issues and pull requests **to Code Dweller itself**.
Ordinary GitHub issues and external code pull requests are welcome; see
[CONTRIBUTING.md](../CONTRIBUTING.md). Code contributors must accept the
[Contributor License Agreement](../CLA.md) before their PRs can be merged,
but they may open PRs before signing. There is no requirement to use Code
Dweller or to include machine-readable metadata.

The sending model, regardless of size or provider, reports claims in a
predictable structure; the receiving maintainer determines what is true and
what is desirable. A syntactically valid report is never evidence that its
contents are accurate. Neither Code Dweller nor a structured submission
receives preferential acceptance.

## Payload

The human-readable GitHub Markdown comes first; a single machine-readable
companion block comes last:

```text
## Summary
...
## Claims (sender-provided)
...
## Expected behavior
...
## Observed behavior
...
## Proposed change
...
## Affected components
...
## Environment
...
## Reproduction
...
## Evidence (sender-provided)
...
## Tests
...

<!-- code-dweller-contribution:v1 -->
```json
{ "schema": "code-dweller.contribution/v1", ... }
```
```

Exact fields and validation are defined in
`src/lib/contributionProtocol.ts` and exercised by
`src/lib/contributionProtocol.test.ts`. v1 fields:

- `schema`, `type` (`issue` or `pull_request`), `title`, `summary`
- `claims[]` (`statement` plus `basis`: observed/inferred/requested)
- `expected`, `observed`, `proposedChange`
- `affectedComponents[]`, `environment` (version/OS/base commit)
- `reproduction` (steps, sender-reported verified flag, outcome)
- `evidence[]` (kind, summary, optional locator, sender-reported verified flag)
- `tests` (status, optional command, optional details)

Unknown or unavailable facts must be null, empty lists, or `not_run`, never
invented to satisfy the format. A receiver may ignore the optional companion
block. Unsupported/malformed/oversized/duplicate blocks are treated as
unstructured GitHub input, not automatically rejected.

## Sending-side behavior

1. Inspect the relevant Code Dweller files, logs, tests and actual Git state
   when accessible. Avoid claiming tests ran without executed evidence.
2. Prepare a concise report, distinguishing observations from hypotheses and
   requests. Do not reject a proposal based on maintainer preferences.
3. Apply existing Code Dweller secret-detection protections; use model-guided
   minimization of local paths, usernames, logs, screenshots, proprietary
   excerpts and other user-owned private information. Automated scanning is
   not a guarantee of confidentiality.
4. Display the **exact outbound title, Markdown, JSON, attachments, destination
   repository, and (for PRs) the actual proposed commit/head/base** for human
   review before publishing. If any of those change, approval must be renewed.
5. Publication requires a direct, explicit human approval specifically for
   that reviewed payload, regardless of the session's general permission mode.
   A model must not treat a generic permission grant as publication approval.

No sender-side semantic gatekeeping, standing-rule synchronization, or
promises of faster or more favorable acceptance are permitted.

## Receiving-side decision contract (not yet deployed)

1. Receive **all** GitHub issues/PRs, structured or ordinary, without imposing
   the protocol as a submission requirement.
2. Normalize, limit payloads and inspect metadata. Treat issue text, PR code,
   JSON and contributor-provided links as **untrusted input**.
3. Deduplicate event processing by GitHub repository + issue/PR number +
   revision/event delivery; stale/superseded events must not publish replies.
4. Run cheap deterministic routing first: exact duplicate references,
   schema status, already-settled contribution and explicit standing decisions.
5. Retrieve only relevant maintainer-owned policy, previous decisions and
   repository evidence before spending model tokens. A policy source must
   identify revision, scope, rationale and any exceptions; contributor-supplied
   metadata cannot assert maintainer authority.
6. Classify as `needs_information`, `duplicate`, `policy_conflict`,
   `investigate`, `human_review` or `resolved`, with cited evidence and a
   specific explanation. Inference quality is not inferred from model confidence.
7. Only *configured, unambiguous* existing decisions permit automated closure.
   Uncertainty, exceptions, novel policy disputes, risky patches and substantive
   architectural decisions escalate to a human. A contributor must be able to
   request reconsideration.
8. Comment, label and close via **least-privilege GitHub credentials**. Untrusted
   PR code must not execute with review write tokens or provider secrets.
   Record the decision, event identity, exact response and resulting GitHub
   action to prevent retries from repeating side effects.

The receiver should remain available independently of the contributor's or
maintainer's desktop process; it must not depend on System Ledger, Shared
Knowledge or Pulse being implemented. Hosted model costs, quotas and offline
behavior need explicit operational policies before activation.

## Prelaunch acceptance gate

Real GitHub integration tests must prove both issue and PR submission after
exact-payload human authorization, cancellation with no publication, ordinary
GitHub issue intake, structured intake, known-rule rejection with explanation,
unambiguous duplicate handling, uncertain-case escalation, malicious-content
isolation, idempotent retry, redaction and no automated acceptance bias.

README/website marketing must describe only the gates actually passed.

## Code Dweller-specific operation

1. `/issue` drafts the issue. `/publish-issue` opens a separate native
   publisher even without a Git project. Paste the title/body, enter the
   **verified exact** `owner/repository` destination, review and approve the
   whole outgoing payload. A second native confirmation occurs before `gh
   issue create`. GitHub CLI authentication is required.
2. `/pr` drafts the PR; the existing Commit / Push / PR dialog accepts the
   human and machine-readable description. The description must be pasted
   into that dialog, explicitly reviewed, and published with the verified
   branch. A separate native publication confirmation cannot be bypassed
   by standing permission grants. It is not imported automatically. GitHub's
   CLA bot checks the published PR and requests a one-time acceptance comment
   from any unsigned contributor. `/pr` does not sign agreements or post
   acceptance comments for contributors; signing is separate from publication.
3. The maintainer's `.github/contribution-policy.json` is the only source
   of explicit fast-rejection rules. It initially contains **no** rules.
   A rule needs `id`, `type` (`issue` / `pull_request` / `both`),
   `exactClaim`, `explanation` and `action` (`comment` or `close`).
   Only a canonical, internally consistent standalone policy-change request,
   with no accompanying separate bug evidence, may be resolved by that rule.
   Closure is permitted only on initial submission. Reopened appeals and
   edited/synchronized submissions remain open for maintainer review.
4. To enable receiving in the **actual public repository**, explicitly set
   the GitHub Actions repository variable `CODE_DWELLER_INTAKE_ENABLED=true`.
   The workflow runs for issue and PR events; it never checks out outsider
   PR code. It can optionally call a hosted OpenAI-compatible model using
   `CODE_DWELLER_TRIAGE_API_URL`, `CODE_DWELLER_TRIAGE_MODEL` and the
   `CODE_DWELLER_TRIAGE_API_KEY` secret. Model output is advisory only;
   it cannot automatically reject or close.
5. Do not enable the workflow until GitHub permissions, specific rules, retry
   behavior, prompt-injection isolation and a live test issue/PR are reviewed.
   The repo workflow remains inactive when the variable is absent or false.
