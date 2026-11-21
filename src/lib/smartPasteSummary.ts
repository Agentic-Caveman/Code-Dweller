import type { InferenceStreamRun } from "../stores/inferenceStreamStore";

// A summary is a complete text-generation task, not a title. The previous
// 220-token ceiling cut off real summaries (including the reported 402-line
// log) after the first heading. Leave room for reasoning and a useful answer.
export const SMART_PASTE_SUMMARY_MAX_TOKENS = 4096;

type SummaryRun = Pick<InferenceStreamRun, "status" | "content" | "reasoningContent" | "done" | "errors">;

export function completedSmartPasteSummary(run: SummaryRun): { summary: string; error: null } | { summary: null; error: string } {
  const reason = run.done?.finishReason?.trim().toLowerCase() ?? "";
  // Output-limit is an explicit terminal failure for a summary, even when a
  // few streamed words are nonempty. Never publish partial content as done.
  if (/^(?:output_limit_reached|length|max_tokens|max_output_tokens|model_length|truncated)$/.test(reason)
    || run.content.includes("[Model output limit reached.")) {
    return {
      summary: null,
      error: "The model reached its output limit before completing the summary. Nothing was attached; retry Summarize first.",
    };
  }
  if (run.status !== "done" || run.errors.length > 0 || reason === "abort" || reason === "cancelled") {
    return { summary: null, error: "The summary generation did not finish successfully. Nothing was attached; retry Summarize first." };
  }

  // Reasoning is not an answer. The old fallback silently published internal
  // reasoning as a "summary" when no visible answer was generated.
  const summary = run.content.trim();
  if (!summary) {
    return { summary: null, error: "The model produced no visible summary. Nothing was attached; retry Summarize first." };
  }
  const lines = summary.split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  // The reported failure displayed **Preparing the_cave workspace** by itself.
  // A solitary markdown heading is not a summary, regardless of finish reason.
  if (lines.length === 1 && (/^#{1,6}\s+\S/.test(lines[0]) || /^\*\*[^*]+\*\*$/.test(lines[0]))) {
    return { summary: null, error: "The model returned only a heading, not a summary. Nothing was attached; retry Summarize first." };
  }
  return { summary, error: null };
}
