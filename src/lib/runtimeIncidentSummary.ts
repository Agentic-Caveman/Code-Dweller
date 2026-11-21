import type { RuntimeActivityItem, SessionTaskSummary } from "../ipc/logs";
import { presentReadableCause } from "./toolTimelinePresentation";

/** A conservative interpretation of recorded evidence, not an inferred diagnosis. */
export interface RuntimeIncidentSummary {
  title: string;
  explanation: string;
  nextStep: string | null;
  evidence: string | null;
  activityId: string | null;
}

function recordedError(activity: RuntimeActivityItem): boolean {
  if (activity.recoveryOutcome === "recovered") return false;
  return activity.kind === "error" || activity.eventSeverity === "error" ||
    activity.severity === "error" || activity.taskOutcome === "failed";
}

function evidenceFor(activity: RuntimeActivityItem): string {
  // The backend deliberately retains provider error text in summary/title.
  // A code-only knownCause may not include it. Never concatenate raw payloads.
  return [activity.summary, activity.title, activity.knownCause, activity.consequence]
    .filter((part): part is string => Boolean(part?.trim()))
    .join("\n");
}

/** Only explicit, short error messages belong in readable prose. The backend's
 * technical records retain all remaining text, including JSON and secrets. */
function safeErrorText(value: string | null | undefined): string | null {
  const text = value?.trim();
  if (!text || text.length > 220 || /[\x00-\x1f\x7f{}\[\]]/.test(text) ||
      /"[^"]+"\s*:/.test(text) || /https?:\/\//i.test(text) ||
      /(?:bearer\s+\S+|(?:api[_-]?key|access[_-]?token|refresh[_-]?token|password|secret|authorization|cookie)\s*[:=]\s*\S+|\bsk-[a-z0-9_-]{8,})/i.test(text)) return null;
  return text;
}

/** The summary may be an event name, a state, or a serialized payload; only a
 * meaningful error message with no technical payload is useful here. */
function explicitErrorSummary(activity: RuntimeActivityItem): string | null {
  for (const value of [activity.summary, activity.title]) {
    const clean = value?.trim().replace(/^(?:(?:Error|errorOccurred)\s*[:—-]\s*)+/i, "");
    const message = safeErrorText(clean);
    if (!message || /^(?:(?:unexpected|unknown|unspecified|unrecognized)\s+(?:failure|error|issue|problem)|failed|failure|error|blocked|errorOccurred|no further detail was recorded\.?|no specific cause was recorded\.?)$/i.test(message)) continue;
    if (!/\b(?:failed|failure|error|exception|exited|timed out|timeout|unavailable|denied|refused|rejected|could not|cannot|missing|not found|disconnected|closed|network|connection|unauthorized)\b/i.test(message)) continue;
    return message.replace(/[.\s]+$/, "") + ".";
  }
  return null;
}

/** Preserve an unfamiliar provider's own message without promoting raw JSON. */
function explicitProviderResponse(activity: RuntimeActivityItem): { status: string; message: string | null } | null {
  if (activity.kind === "toolExecution") return null;
  const parts = [activity.summary, activity.title];
  const status = parts.join(" ").match(/\bHTTP\s+(\d{3})\b/i)?.[1];
  if (!status) return null;
  for (const part of parts) {
    if (!part) continue;
    const jsonStart = part.indexOf('{');
    if (jsonStart < 0) continue;
    try {
      const parsed: unknown = JSON.parse(part.slice(jsonStart));
      if (!parsed || typeof parsed !== "object") continue;
      const object = parsed as Record<string, unknown>;
      const nested = object.error && typeof object.error === "object" ? object.error as Record<string, unknown> : object;
      const message = safeErrorText(typeof nested.message === "string" ? nested.message :
        typeof object.error === "string" ? object.error : null);
      if (!message) continue;
      return { status, message };
    } catch {
      // Some legacy logs have truncated JSON. Keep the HTTP status truthful.
    }
  }
  return { status, message: null };
}

export function describeRecordedFailure(activity: RuntimeActivityItem): RuntimeIncidentSummary | null {
  if (!recordedError(activity) || !["error", "modelRun", "requestFinalization"].includes(activity.kind)) return null;
  const evidence = evidenceFor(activity);
  const base = { activityId: activity.id, evidence: null as string | null };

  if (/no endpoints found that support image input/i.test(evidence)) {
    return {
      ...base,
      title: "The selected model endpoint couldn't accept the image",
      explanation: "The provider couldn't find an image-capable endpoint for this request, so it rejected the message before the model could answer.",
      nextStep: "Choose a model or endpoint that supports images, or remove the image and try again.",
      evidence: "Provider rejected image input (HTTP 404).",
    };
  }
  if (/(?:\bHTTP\s*429\b|rate[ -]?limit(?:ed|ing)?|too many requests)/i.test(evidence)) {
    return {
      ...base,
      title: "The provider limited the request rate",
      explanation: "The provider reported that too many requests were being made.",
      nextStep: "Try again after the provider's rate limit clears.",
      evidence: "Provider rate-limit response.",
    };
  }
  if (/(?:\bHTTP\s*401\b|\bunauthorized\b|invalid api key|invalid authentication)/i.test(evidence)) {
    return {
      ...base,
      title: "The provider rejected the credentials",
      explanation: "The request was rejected because its authentication was not accepted.",
      nextStep: "Check the provider connection or sign in again.",
      evidence: "Provider authentication rejection.",
    };
  }
  if (/(?:\bHTTP\s*403\b|\bforbidden\b)/i.test(evidence)) {
    return {
      ...base,
      title: "The provider denied access",
      explanation: "The provider refused this request. The record does not establish which permission or entitlement was missing.",
      nextStep: "Check access to the selected model in the provider settings.",
      evidence: "Provider access rejection.",
    };
  }
  if (/(?:\bHTTP\s*504\b|\btimed out\b|\btimeout\b)/i.test(evidence)) {
    return {
      ...base,
      title: "The request timed out",
      explanation: "The request didn't finish before a recorded time limit was reached.",
      nextStep: "Retry the request; if it repeats, check the model or provider connection.",
      evidence: "Timeout recorded.",
    };
  }
  if (/\bHTTP\s*404\b/i.test(evidence)) {
    const provider = explicitProviderResponse(activity);
    if (provider?.message) {
      return {
        ...base,
        title: "The provider couldn't complete the request",
        explanation: `The provider reported: ${provider.message}`,
        nextStep: "Check the provider's message and the selected model or endpoint.",
        evidence: `Provider returned HTTP ${provider.status}.`,
      };
    }
    return {
      ...base,
      title: "The provider couldn't route the request",
      explanation: "The provider returned HTTP 404. The recorded error doesn't establish whether the model, endpoint, or a requested capability was unavailable.",
      nextStep: "Check that the selected model and endpoint are available for this request.",
      evidence: "Provider returned HTTP 404.",
    };
  }
  const provider = explicitProviderResponse(activity);
  if (provider) {
    return {
      ...base,
      title: "The provider couldn't complete the request",
      explanation: provider.message
        ? `The provider reported: ${provider.message}`
        : `The provider returned HTTP ${provider.status}, but no specific explanation was available in the activity record.`,
      nextStep: "Check the provider connection or endpoint; retry if appropriate.",
      evidence: `Provider returned HTTP ${provider.status}.`,
    };
  }
  if (/\bllama-server exited unexpectedly\b/i.test(evidence)) {
    return {
      ...base,
      title: "The local model server exited unexpectedly",
      explanation: "The llama-server process exited unexpectedly. The record does not identify why it exited.",
      nextStep: "Check Technical details for the recorded process exit code.",
      evidence: "Local model server exit recorded.",
    };
  }
  if (activity.kind === "error") {
    const explanation = presentReadableCause(activity.knownCause) ?? explicitErrorSummary(activity);
    if (explanation) return { ...base, title: "An error was recorded", explanation, nextStep: null };
  }
  return null;
}

export function summarizeRuntimeIncident(
  activities: RuntimeActivityItem[],
  summary: SessionTaskSummary | null,
): RuntimeIncidentSummary | null {
  const completed = /^(?:completed|complete|success|succeeded|answered)$/i.test(summary?.state?.trim() ?? "") &&
    !/^(?:failed|failure|error|blocked)$/i.test(summary?.taskResult?.trim() ?? "") &&
    summary?.attentionState !== "needs_attention" && summary?.unresolvedIncidents.length === 0;
  // Old failed attempts can remain in an otherwise completed session. They
  // belong in its timeline, not in the headline as a current blocking issue.
  if (completed) return null;
  // The latest *terminal request* is authoritative when one is recorded. A
  // previous turn's provider error must not become the cause of a different
  // failed request just because it is more descriptive.
  const failures = activities.filter(recordedError);
  const byTime = (a: RuntimeActivityItem, b: RuntimeActivityItem) =>
    (Date.parse(b.startedAt ?? "") || 0) - (Date.parse(a.startedAt ?? "") || 0);
  const terminal = activities
    .filter((activity) => activity.kind === "requestFinalization")
    .sort(byTime)[0];
  const terminalResult = terminal?.taskOutcome?.trim().toLowerCase();
  if (["completed", "complete", "success", "succeeded", "answered"].includes(terminalResult ?? "") &&
      summary?.attentionState !== "needs_attention") return null;

  const dated = failures
    .map((activity) => ({ activity, time: Date.parse(activity.startedAt ?? "") }))
    .filter((item) => Number.isFinite(item.time))
    .sort((left, right) => right.time - left.time);
  const latest = dated[0];
  const requestId = terminal?.requestId?.trim() || latest?.activity.requestId?.trim();
  const currentFailures = requestId
    ? failures.filter((activity) => activity.requestId?.trim() === requestId)
    : latest
      ? failures.filter((activity) => activity.id === latest.activity.id ||
          (activity.startedAt && Date.parse(activity.startedAt) === latest.time))
      : failures;
  // Older errorOccurred records frequently have no request id even when the
  // terminal record does. A *single* unlinked error immediately preceding the
  // failed terminal is usable evidence, but only if there is no conflicting
  // request identity or multiple candidates to guess between.
  if (terminal && !currentFailures.some((activity) => describeRecordedFailure(activity))) {
    const terminalAt = Date.parse(terminal.startedAt ?? "");
    const adjacent = failures.filter((activity) => {
      if (activity.kind !== "error") return false;
      if (requestId && activity.requestId?.trim() && activity.requestId !== requestId) return false;
      if (terminal.runId && activity.runId && terminal.runId !== activity.runId) return false;
      const at = Date.parse(activity.startedAt ?? "");
      return Number.isFinite(at) && Number.isFinite(terminalAt) &&
        at <= terminalAt && terminalAt - at <= 10_000;
    });
    if (adjacent.length === 1 && !currentFailures.includes(adjacent[0]!)) {
      currentFailures.push(adjacent[0]!);
    }
  }
  for (const activity of currentFailures) {
    const match = describeRecordedFailure(activity);
    if (match) return match;
  }

  const sessionFailed = [summary?.state, summary?.taskResult]
    .some((value) => /^(failed|failure|error|blocked)$/i.test(value?.trim() ?? ""));
  if (!sessionFailed && failures.length === 0 && summary?.attentionState !== "needs_attention") return null;

  return {
    title: "The request failed",
    explanation: "No specific cause was recorded.",
    nextStep: currentFailures.some((activity) => activity.kind === "error")
      ? "Expand the recorded error to inspect its Technical details."
      : "Review Technical records for the available event fields.",
    evidence: null,
    activityId: currentFailures[0]?.id ?? null,
  };
}
