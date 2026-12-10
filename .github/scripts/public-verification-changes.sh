#!/usr/bin/env bash
set -euo pipefail

# Main, manual runs, and explicit reruns always execute Windows verification.
[[ $GITHUB_EVENT_NAME == pull_request && $GITHUB_RUN_ATTEMPT == 1 ]] || exit 0
[[ $(git rev-parse HEAD^1) == "$PR_BASE_SHA" && $(git rev-parse HEAD^2) == "$PR_HEAD_SHA" ]] || exit 0

# Some build inputs live under docs/, so only exempt known metadata files.
verification_inputs=(
  .
  ':(exclude,top,literal).github/FUNDING.yml'
  ':(exclude,top,literal).github/CLA_SETUP.md'
  ':(exclude,top,literal)README.md'
  ':(exclude,top,literal)CONTRIBUTING.md'
)
same_inputs() {
  git diff --quiet --no-ext-diff --no-renames --ignore-submodules=none \
    "$1" "$2" -- "${verification_inputs[@]}"
}

if same_inputs "$PR_BASE_SHA" HEAD; then
  echo 'No build or test inputs changed in the PR.'
  echo 'skip=true' >> "$GITHUB_OUTPUT"
  exit 0
fi

# PR-wide paths still include code after a metadata-only follow-up commit.
# Look for an actual Windows result for the same inputs and same target base.
runs=$(gh api --method GET "repos/$GITHUB_REPOSITORY/actions/workflows/public-verification.yml/runs" \
  -f event=pull_request -f status=completed -f branch="$PR_HEAD_REF" -F per_page=20 \
  --jq '.workflow_runs[] | [.id, .run_attempt, .head_sha] | @tsv')
prefix="Run public verification for PR $PR_NUMBER at "
while IFS=$'\t' read -r run attempt previous_head; do
  [[ $previous_head =~ ^[0-9a-f]{40}$ && $previous_head != "$PR_HEAD_SHA" ]] || continue
  steps=$(gh api "repos/$GITHUB_REPOSITORY/actions/runs/$run/attempts/$attempt/jobs" \
    --jq '.jobs[] | select(.name == "verify") | .steps[]? | select(.name | startswith("Run public verification for PR ")) | [.name, .conclusion] | @tsv')
  while IFS=$'\t' read -r step verdict; do
    [[ $step == "$prefix"* && $verdict != skipped ]] || continue
    previous_merge=${step#"$prefix"}
    [[ $previous_merge =~ ^[0-9a-f]{40}$ ]] || continue

    # Actions reports the branch SHA for PR runs. The step name records the
    # actual merge checkout. Compare both trees, including the workflow itself.
    if ! git cat-file -e "$previous_merge^{commit}" 2>/dev/null && ! git fetch --quiet --no-tags --depth=2 origin "$previous_merge"; then
      exit 0
    fi
    [[ $(git rev-parse "$previous_merge^1") == "$PR_BASE_SHA" ]] || continue
    [[ $(git rev-parse "$previous_merge^2") == "$previous_head" ]] || continue
    same_inputs "$previous_head" "$PR_HEAD_SHA" || continue
    same_inputs "$previous_merge" HEAD || continue
    [[ $verdict == success ]] || exit 0

    echo "Identical build and test inputs passed Windows verification in run $run."
    echo 'skip=true' >> "$GITHUB_OUTPUT"
    exit 0
  done <<< "$steps"
done <<< "$runs"
