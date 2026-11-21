import type { InferenceErrorPayload } from "../ipc/inference";

function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  if (error && typeof error === "object") {
    const value = error as { detail?: unknown; message?: unknown; error?: unknown };
    return errorText(value.detail ?? value.message ?? value.error ?? "Inference failed.");
  }
  return "Inference failed.";
}

/** Human-facing text only. The original provider error remains in execution logs. */
export function inferenceFailureMessage(error: unknown, typed?: InferenceErrorPayload | null): string {
  const raw = errorText(error);
  const code = typed?.failureCode;
  const providerCode = typed?.providerCode;
  if (code === "provider_quota_exhausted" ||
      /usage_limit_reached|INFERENCE_CAP_ERROR|insufficient_quota|subscription_exhausted|billing_hard_limit_reached/i.test(providerCode ?? raw)) {
    const reset = typed?.resetAt ? Date.parse(typed.resetAt) : NaN;
    return Number.isFinite(reset)
      ? `Usage limit reached. Resets ${new Date(reset).toLocaleString([], { dateStyle: "medium", timeStyle: "short" })}.`
      : "Usage limit reached. Send another message when your allowance resets.";
  }
  if (code === "provider_rate_limited" || /rate_limit_exceeded|too many requests|HTTP 429/i.test(raw)) {
    return "Too many requests. The provider is temporarily limiting requests.";
  }
  if (code === "provider_authentication_rejected") return "Provider authentication failed. Reconnect the provider in Model Control Center.";
  if (code === "provider_unavailable") return "The provider is unavailable. Try again later.";
  if (code === "provider_timeout") return "The provider timed out. Try again.";
  // Preserve the normal error for unrelated failures; never show the provider's raw JSON envelope.
  if (/\{\s*"error"\s*:|subscription responses HTTP|inference HTTP\s+\d+/i.test(raw)) {
    return "The model request failed. See Runtime Logs for technical details.";
  }
  return raw.replace(/^Error:\s*/i, "").slice(0, 280);
}
