import { describe, expect, test } from "bun:test";
import { inferenceFailureMessage } from "../src/lib/inferenceFailureMessage";
import type { InferenceErrorPayload } from "../src/ipc/inference";

const event = (failureCode: string, resetAt?: string): InferenceErrorPayload => ({
  requestId: "r", error: "provider HTTP 429", failureCode, resetAt,
});

describe("user-visible inference failures", () => {
  test("quota reset is legible without provider JSON and retry instructions", () => {
    const message = inferenceFailureMessage(
      'subscription responses HTTP 429: {"error":{"type":"usage_limit_reached"}}',
      event("provider_quota_exhausted", "2026-10-27T01:37:34Z"),
    );
    expect(message).toContain("Usage limit reached");
    expect(message).toContain("Resets");
    expect(message).not.toContain("HTTP");
    expect(message).not.toContain("{");
  });
  test("transient rate limit is not misclassified as quota exhaustion", () => {
    expect(inferenceFailureMessage("HTTP 429", event("provider_rate_limited"))).toContain("Too many requests");
  });
  test("typed and ordinary errors retain distinct actions", () => {
    expect(inferenceFailureMessage("failed", event("provider_authentication_rejected"))).toContain("Reconnect");
    expect(inferenceFailureMessage("Session stopped. Use /resume to continue.")).toContain("/resume");
    expect(inferenceFailureMessage({ code: "INFERENCE_CALL_FAILED", message: { detail: "inference HTTP 500: {}" } }))
      .toContain("Runtime Logs");
  });
});
