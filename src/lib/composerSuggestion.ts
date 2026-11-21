/** Optional footer on the EXISTING final model response. No extra inference. */
export const SUGGESTION_OPEN = "⟦COMPOSER_SUGGESTION⟧";
export const SUGGESTION_CLOSE = "⟦/COMPOSER_SUGGESTION⟧";

export const COMPOSER_SUGGESTION_INSTRUCTION = [
  "# Optional composer suggestion (UI field, not answer text)",
  "Only on your FINAL user-facing answer, after all tools and work are finished,",
  "you may supply a suggested next message for the USER to send YOU.",
  "This is a concrete follow-up instruction written in the user's voice,",
  "not part of your answer, a status update, a summary, or a command you execute.",
  "Choose a useful next action supported by work just completed; do not repeat",
  "the original task, invent unfinished work, or suggest something already done.",
  "Example: after implementing a feature but not running tests, a suggestion is",
  "'Run the relevant regression tests and check for failures.'",
  "If a real follow-up is useful, append EXACTLY one new line at the very end:",
  "⟦COMPOSER_SUGGESTION⟧Your optional next user prompt⟦/COMPOSER_SUGGESTION⟧",
  "Use plain text, at most 200 characters, no Markdown or extra text after it.",
  "If no worthwhile follow-up exists, omit the entire block. Never emit this",
  "field in a tool-call pass, reasoning, progress update, or intermediate turn.",
].join("\n");

/** A disabled preference contributes no instruction tokens at all. */
export function composerSuggestionInstruction(enabled: boolean): string {
  return enabled ? COMPOSER_SUGGESTION_INSTRUCTION : "";
}

/** Only a new user-owned prompt replaces the prior user's composer proposal.
 * Automatic workflow/review deliveries and opt-in quota retry aren't a new
 * instruction from the user. */
export function isUserOwnedComposerTurn(
  successorNonHuman: boolean,
  quotaResetRetry: boolean,
): boolean {
  return !successorNonHuman && !quotaResetRetry;
}

export function validComposerSuggestion(candidate: string): string | null {
  const cleaned = candidate.replace(/\s+/g, " ").trim();
  if (cleaned.length < 8 || cleaned.length > 240 ||
      /[⟦⟧]|<\/?(?:script|system)|```/i.test(cleaned)) return null;
  return cleaned;
}

/** Only accept a COMPLETE block at the END of an otherwise successful answer. */
export function extractComposerSuggestion(content: string): string | null {
  const opening = content.lastIndexOf(SUGGESTION_OPEN);
  if (opening < 0) return null;
  if (opening > 0 && content[opening - 1] !== "\n") return null;
  const remainder = content.slice(opening + SUGGESTION_OPEN.length);
  const closing = remainder.indexOf(SUGGESTION_CLOSE);
  if (closing < 0 || remainder.slice(closing + SUGGESTION_CLOSE.length).trim()) return null;
  return validComposerSuggestion(remainder.slice(0, closing));
}

/** Backstop for fallback/reattachment content reconstructed from raw tokens. */
export function stripComposerSuggestionBlocks(content: string): string {
  let output = "";
  let remaining = content;
  while (remaining) {
    const opening = remaining.indexOf(SUGGESTION_OPEN);
    if (opening < 0) { output += remaining; break; }
    output += remaining.slice(0, opening);
    const closing = remaining.indexOf(SUGGESTION_CLOSE, opening + SUGGESTION_OPEN.length);
    if (closing < 0) break; // Incomplete metadata is not visible answer prose.
    remaining = remaining.slice(closing + SUGGESTION_CLOSE.length);
  }
  // A stopped/reattached response can end halfway through the opening marker.
  // The live scrubber withheld it, so raw fallback must do the same.
  for (let length = Math.min(output.length, SUGGESTION_OPEN.length - 1); length > 0; length--) {
    if (output.endsWith(SUGGESTION_OPEN.slice(0, length))) {
      output = output.slice(0, -length);
      break;
    }
  }
  return output.trimEnd();
}

/** Stream scrubber: never present even a PARTIAL metadata delimiter. */
export function createComposerSuggestionFilter() {
  let pending = "";
  let hidden = false;
  const push = (chunk: string): string => {
    pending += chunk;
    if (hidden) {
      const closing = pending.indexOf(SUGGESTION_CLOSE);
      if (closing < 0) {
        // Bounded tail to match a closing delimiter split between tokens.
        pending = pending.slice(-(SUGGESTION_CLOSE.length - 1));
        return "";
      }
      const after = pending.slice(closing + SUGGESTION_CLOSE.length);
      pending = "";
      hidden = false;
      return push(after);
    }
    const marker = pending.indexOf(SUGGESTION_OPEN);
    if (marker >= 0) {
      const visible = pending.slice(0, marker);
      const afterOpening = pending.slice(marker + SUGGESTION_OPEN.length);
      pending = "";
      hidden = true;
      // A single provider chunk can contain the entire footer AND the next
      // pass. Consume its remainder instead of dropping following answer text.
      return visible + push(afterOpening);
    }
    // Withhold only the suffix that COULD become the opening delimiter.
    let held = 0;
    for (let length = Math.min(pending.length, SUGGESTION_OPEN.length - 1); length > 0; length--) {
      if (pending.endsWith(SUGGESTION_OPEN.slice(0, length))) { held = length; break; }
    }
    const visible = pending.slice(0, pending.length - held);
    pending = pending.slice(pending.length - held);
    return visible;
  };
  return {
    push,
    reset: () => { pending = ""; hidden = false; },
    finish: () => {
      // Any held suffix is an incomplete opening delimiter, not answer text.
      const visible = "";
      pending = "";
      return visible;
    },
  };
}
