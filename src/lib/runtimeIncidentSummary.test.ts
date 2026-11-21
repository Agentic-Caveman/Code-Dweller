import { describe, expect, test } from "bun:test";
import type { RuntimeActivityItem, SessionTaskSummary } from "../ipc/logs";
import { describeRecordedFailure, summarizeRuntimeIncident } from "./runtimeIncidentSummary";
import { buildReadableActivityDetail, buildReadableActivityRow } from "./runtimeLogsNavigator";

function activity(overrides: Partial<RuntimeActivityItem>): RuntimeActivityItem {
  return {
    id: "error|123",
    kind: "error",
    category: "Errors",
    title: "Error: unknown failure",
    summary: "unknown failure",
    severity: "error",
    eventSeverity: "error",
    relatedAttempts: [],
    navigationTargets: [],
    technicalEvidence: [],
    rawEventRefs: [],
    ...overrides,
  };
}

function failed(): SessionTaskSummary {
  return {
    state: "failed", taskResult: "failed", unresolvedIncidents: [], recoveredIncidents: [],
    attentionState: "needs_attention", currentAttention: [],
    coverage: { complete: false, eventCount: 5, truncated: false, missingSources: [] },
  };
}

describe("runtime incident explanation", () => {
  const providerError = `inference HTTP 404 Not Found: {"error":{"message":"No endpoints found that support image input","code":404,"metadata":{"routing_funnel":[{"step":"Initial Endpoints","endpoint_count":1}],"failed_routing_step":"Filter by Image Support"}}}`;

  test("the actual image-input 404 becomes an explanation with a usable next step", () => {
    const error = activity({ title: `Error: ${providerError}`, summary: providerError });
    const incident = summarizeRuntimeIncident([
      error,
      activity({ id: "prepared", kind: "modelRun", action: "modelRequestPrepared", severity: "info", eventSeverity: "info", title: "modelRequestPrepared" }),
      activity({ id: "ended", kind: "requestFinalization", action: "requestFinalized", title: "requestFinalized", summary: "failed", taskOutcome: "failed" }),
      activity({ id: "generic", title: "errorOccurred", summary: "No further detail was recorded." }),
    ], failed());
    expect(incident?.title).toContain("image");
    expect(incident?.explanation).toContain("provider");
    expect(incident?.nextStep).toContain("remove the image");
    expect(incident?.activityId).toBe(error.id);
    const row = buildReadableActivityRow(error);
    expect(row.title).toBe(incident?.title);
    expect(row.description).toBe(incident?.explanation);
    expect(row.description).not.toContain("routing_funnel");
    expect(buildReadableActivityDetail(error).narrative).toContain("Choose a model");
  });

  test("a recorded preparation step isn't mislabeled outcome unknown", () => {
    const prepared = activity({ kind: "modelRun", action: "modelRequestPrepared", title: "Model activity: modelRequestPrepared", summary: "prepared", severity: "info", eventSeverity: "info" });
    expect(buildReadableActivityRow(prepared).title).toBe("Prepared a model request");
    expect(buildReadableActivityRow(prepared).statusLabel).toBe("Recorded");
  });

  test("known failures have limited truthful explanations", () => {
    expect(describeRecordedFailure(activity({ summary: "inference HTTP 429 Too Many Requests" }))?.nextStep).toContain("rate limit");
    expect(describeRecordedFailure(activity({ summary: "HTTP 401 Unauthorized" }))?.title).toContain("credentials");
    expect(describeRecordedFailure(activity({ summary: "HTTP 403 Forbidden" }))?.explanation).toContain("does not establish");
    expect(describeRecordedFailure(activity({ summary: "HTTP 504 timeout" }))?.title).toContain("timed out");
    expect(describeRecordedFailure(activity({ summary: "HTTP 404 Not Found" }))?.explanation).toContain("doesn't establish");
  });

  test("unfamiliar provider errors use the explicit provider message, not raw JSON", () => {
    const error = activity({ summary: 'inference HTTP 502 Bad Gateway: {"error":{"message":"Upstream temporarily unavailable","code":502}}' });
    const result = describeRecordedFailure(error);
    expect(result?.explanation).toBe("The provider reported: Upstream temporarily unavailable");
    expect(result?.evidence).toBe("Provider returned HTTP 502.");
    expect(result?.explanation).not.toContain("{\"error\"");
  });

  test("a recorded subscription HTTP 402 explains exhausted credits without raw payloads", () => {
    const error = activity({
      summary: 'errorOccurred — subscription responses HTTP 402 Payment Required: {"code":"personal-team-blocked:spending-limit","error":"You have run out of credits"}',
    });
    const result = describeRecordedFailure(error);
    expect(result?.explanation).toContain("You have run out of credits");
    expect(buildReadableActivityRow(error).description).toContain("You have run out of credits");
    expect(result?.explanation).not.toContain("personal-team-blocked");
    expect(result?.explanation).not.toContain("{\"code\"");
  });

  test("an unexpected local server exit is described without exposing process metadata", () => {
    const error = activity({ summary: "errorOccurred — llama-server exited unexpectedly (pid=15648, code=Some(-1073740791))" });
    expect(describeRecordedFailure(error)?.title).toContain("local model server");
    expect(buildReadableActivityRow(error).description).toContain("exited unexpectedly");
    expect(buildReadableActivityRow(error).description).not.toContain("pid=");
    expect(buildReadableActivityDetail(error).narrative).toContain("Technical details");
  });

  test("safe structured causes explain errors, while unsafe or generic records have no invented cause", () => {
    const mapped = activity({ summary: "errorOccurred", knownCause: "validation_failed" });
    expect(buildReadableActivityRow(mapped).description).toBe("A recorded check did not pass.");
    expect(buildReadableActivityDetail(mapped).narrative).toBe("");

    const plain = activity({ summary: "errorOccurred — Connection refused by model provider" });
    expect(buildReadableActivityRow(plain).description).toBe("Connection refused by model provider.");
    expect(buildReadableActivityDetail(plain).narrative).toBe("");

    for (const summary of [
      "errorOccurred",
      'errorOccurred — {"error":"token=super-secret-value"}',
      "errorOccurred — Connection failed: authorization=Bearer-secret",
      "errorOccurred — Network failure at https://provider.example/?token=private",
    ]) {
      const row = buildReadableActivityRow(activity({ summary, title: "Error: errorOccurred" }));
      expect(row.description).toBe("No specific cause was recorded.");
      expect(row.hasReadableDetail).toBe(true);
      expect(buildReadableActivityDetail(activity({ summary, title: "Error: errorOccurred" })).narrative).toBe("");
    }
  });

  test("tool failures containing HTTP text aren't misreported as model-provider errors", () => {
    const tool = activity({ kind: "toolExecution", action: "run_command", summary: "curl returned HTTP 401 Unauthorized" });
    expect(describeRecordedFailure(tool)).toBeNull();
  });

  test("unrecognized failures are admitted without inventing a cause", () => {
    const result = summarizeRuntimeIncident([activity({ summary: "unexpected internals" })], failed());
    expect(result?.explanation).toBe("No specific cause was recorded.");
    expect(result?.nextStep).toContain("Technical details");
    expect(result?.evidence).toBeNull();
    const row = buildReadableActivityRow(activity({ summary: "unexpected internals" }));
    expect(row.title).toBe("An error was recorded");
    expect(row.description).toBe("No specific cause was recorded.");
    expect(row.statusLabel).toBe("Error recorded");
  });

  test("a failed finalization without an error row points to an available technical view", () => {
    const finalization = activity({ kind: "requestFinalization", summary: "failed", taskOutcome: "failed" });
    const incident = summarizeRuntimeIncident([finalization], failed());
    expect(incident?.explanation).toBe("No specific cause was recorded.");
    expect(incident?.nextStep).toContain("Technical records");
    expect(incident?.nextStep).not.toContain("Expand the recorded error");
  });

  test("recovered failures aren't presented as current incidents", () => {
    const recovered = activity({ recoveryOutcome: "recovered", summary: "HTTP 401 Unauthorized" });
    expect(summarizeRuntimeIncident([recovered], {
      ...failed(), state: "completed", taskResult: "completed", attentionState: "none",
    })).toBeNull();
    expect(buildReadableActivityRow(recovered).statusLabel).toBe("Recovered");
  });

  test("a success with no error does not acquire a fabricated incident", () => {
    expect(summarizeRuntimeIncident([], {
      ...failed(), state: "completed", taskResult: "completed", attentionState: "none",
    })).toBeNull();
  });

  test("older failed attempts do not replace an authoritative successful session result", () => {
    expect(summarizeRuntimeIncident([activity({ summary: "HTTP 401 Unauthorized" })], {
      ...failed(), state: "completed", taskResult: "completed", attentionState: "none",
    })).toBeNull();
  });

  test("an earlier turn's known failure is not assigned to a different later failed turn", () => {
    const older = activity({ id: "old", requestId: "turn-a", startedAt: "2026-11-11T10:00:00Z", summary: "inference HTTP 401 Unauthorized" });
    const recent = activity({ id: "new", requestId: "turn-b", startedAt: "2026-11-11T10:05:00Z", summary: "unexpected failure" });
    const result = summarizeRuntimeIncident([older, recent], failed());
    expect(result?.title).toBe("The request failed");
    expect(result?.activityId).toBe("new");
  });

  test("a single unlinked error immediately before failed finalization remains visible", () => {
    const error = activity({ id: "e", requestId: null, startedAt: "2026-11-11T07:29:58Z", summary: "inference HTTP 404: No endpoints found that support image input" });
    const finalized = activity({
      id: "terminal", kind: "requestFinalization", requestId: "request-x", taskOutcome: "failed",
      startedAt: "2026-11-11T07:29:59Z", summary: "failed", severity: "info", eventSeverity: "info",
    });
    expect(summarizeRuntimeIncident([finalized, error], failed())?.title).toContain("image");
  });
});
