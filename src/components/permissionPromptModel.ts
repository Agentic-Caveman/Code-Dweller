import type { PermissionDecision } from "../ipc/permissions";
import type { PermissionRequestEvent } from "../stores/permissionStore";

export type PermissionPromptDetail = {
  label: string;
  value: string;
  pre?: boolean;
};

export type PermissionPromptView = {
  title: string;
  agentIntentText: string;
  agentIntentAvailable: boolean;
  assessment: string;
  targetDetails: PermissionPromptDetail[];
  missingFields: string[];
};

const MISSING_TITLE = "Missing permission title";
const MISSING_ASSESSMENT = "Review the requested action and target before approving.";
const MISSING_TARGET = "Missing target details";

function str(value: unknown): string | undefined {
  return typeof value === "string" && value.trim().length > 0 ? value.trim() : undefined;
}

function bool(value: unknown): boolean | undefined {
  return typeof value === "boolean" ? value : undefined;
}

function detail(label: string, value: unknown, pre = false): PermissionPromptDetail | null {
  const text = str(value);
  return text ? { label, value: text, pre } : null;
}

function targetDetails(targetView: unknown): PermissionPromptDetail[] {
  if (!targetView || typeof targetView !== "object") return [];
  const target = targetView as Record<string, unknown>;
  return [
    detail("summary", target.summary),
    detail("path", target.path),
    detail("Runs from", target.cwd),
    detail("Command", target.commandPreview, true),
    detail("url", target.url),
    detail("query", target.query),
    detail("origin", target.origin),
  ].filter((entry): entry is PermissionPromptDetail => entry !== null);
}

function isDebugClassifierText(value: string | undefined): boolean {
  if (!value) return false;
  const lower = value.toLowerCase();
  return lower.includes("opaque") || lower.includes("encoded") || lower.includes("piped-down");
}

function plainRisk(value: string): string {
  const lower = value.toLowerCase();
  if (lower.includes("opaque") || lower.includes("encoded") || lower.includes("piped-down")) {
    return "Code Dweller cannot clearly classify this command.";
  }
  return value;
}

export function permissionMissingFields(request: PermissionRequestEvent): string[] {
  const missing: string[] = [];
  if (!str(request.userFacingTitle)) missing.push("userFacingTitle");
  if (!str(request.userFacingRisk)) missing.push("userFacingRisk");
  if (!str(request.reason)) missing.push("reason");
  if (targetDetails(request.targetView).length === 0) missing.push("targetView");
  return missing;
}

export function permissionMissingFieldsDiagnostic(missingFields: string[]): string | null {
  if (missingFields.length === 0) return null;
  return `[permission-prompt] Missing backend-rich permission fields: ${missingFields.join(", ")}`;
}

export function logPermissionMissingFields(
  missingFields: string[],
  diagnostic: (message: string) => void = console.warn,
): void {
  const message = permissionMissingFieldsDiagnostic(missingFields);
  if (message) diagnostic(message);
}

export function buildPermissionPromptView(
  request: PermissionRequestEvent,
  diagnostic?: (message: string) => void,
): PermissionPromptView {
  const missingFields = permissionMissingFields(request);
  if (diagnostic) logPermissionMissingFields(missingFields, diagnostic);
  const targets = targetDetails(request.targetView);
  const agentIntentAvailable = bool(request.agentIntentAvailable) ?? Boolean(str(request.agentIntentText) ?? str(request.agentIntent));
  const agentIntentText = agentIntentAvailable
    ? str(request.agentIntentText) ?? str(request.agentIntent) ?? "No agent-stated intent available."
    : str(request.agentIntentText) ?? "No separate agent intent was provided for this request.";
  const rawRisk = str(request.userFacingRisk);
  const assessment = plainRisk(
      str(request.appAssessmentText) ??
      str(request.reason) ??
      (rawRisk && !isDebugClassifierText(rawRisk) ? rawRisk : MISSING_ASSESSMENT),
  );

  return {
    title: str(request.userFacingTitle) ?? MISSING_TITLE,
    agentIntentText: agentIntentAvailable ? agentIntentText : "",
    agentIntentAvailable,
    assessment,
    targetDetails: targets.length > 0 ? targets : [{ label: "targetView", value: MISSING_TARGET }],
    missingFields,
  };
}

export function permissionAllowDecision(
  scope: Exclude<PermissionDecision, "deny">,
): Exclude<PermissionDecision, "deny"> {
  return scope;
}

export function permissionDenyContext(context: string): string | undefined {
  const trimmed = context.trim();
  return trimmed.length > 0 ? trimmed : undefined;
}
