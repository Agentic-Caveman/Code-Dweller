import { expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { RuntimeActivityItem, SessionTaskSummary } from "../ipc/logs";
import { summarizeRuntimeIncident } from "../lib/runtimeIncidentSummary";
import { RuntimeIncidentLead } from "./LogsWorkspace";

test("Runtime Logs shows the actual failure and next step without nested records", () => {
  const message = 'inference HTTP 404 Not Found: {"error":{"message":"No endpoints found that support image input","code":404,"metadata":{"failed_routing_step":"Filter by Image Support"}}}';
  const error: RuntimeActivityItem = {
    id: "error|4", kind: "error", category: "Errors", title: `Error: ${message}`, summary: message,
    requestId: "turn-1", status: "failed", severity: "error", eventSeverity: "error",
    startedAt: "2026-11-11T12:29:58Z", relatedAttempts: [], navigationTargets: [], technicalEvidence: [], rawEventRefs: [],
  };
  const summary: SessionTaskSummary = {
    state: "failed", taskResult: "failed", unresolvedIncidents: [], recoveredIncidents: [],
    attentionState: "needs_attention", currentAttention: [],
    coverage: { complete: true, eventCount: 5, truncated: false, missingSources: [] },
  };
  const incident = summarizeRuntimeIncident([error], summary);
  expect(incident).not.toBeNull();
  const html = renderToStaticMarkup(<RuntimeIncidentLead incident={incident!} currentModel={{ modelId: "baidu/ernie-5.5-flash", providerId: "openrouter" }} />);
  expect(html).toContain('data-runtime-incident-lead="true"');
  expect(html).toContain("The selected model endpoint couldn");
  expect(html).toContain("couldn&#x27;t find an image-capable endpoint");
  expect(html).toContain("Choose a model or endpoint that supports images");
  expect(html).toContain("Currently selected for this session: baidu/ernie-5.5-flash · openrouter");
  expect(html).not.toContain("routing_funnel");
  expect(html).not.toContain("Outcome unknown");
  expect(html).not.toContain("<details");
});
