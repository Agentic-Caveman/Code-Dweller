import type { PermissionDecision } from "../ipc/permissions";
import type { PermissionRequestEvent } from "../stores/permissionStore";

export type PermissionPromptDetail = {
  label: string;
  value: string;
  pre?: boolean;
};

export type PermissionPromptView = {
  title: string;
  risk: string;
  agentIntent: string | null;
  assessment: string;
  targetDetails: PermissionPromptDetail[];
  auditDetails: PermissionPromptDetail[];
  verifiedFacts: string[];
  uncertainty: string | null;
  missingFields: string[];
};

const MISSING_TITLE = "Missing permission title";
const MISSING_RISK = "Missing permission risk";
const MISSING_REASON = "Missing permission reason";
const MISSING_TARGET = "Missing target details";

function str(value: unknown): string | undefined {
  return typeof value === "string" && value.trim().length > 0 ? value.trim() : undefined;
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
  ].filter((entry): entry is PermissionPromptDetail => entry !== null);
}

function plainRisk(value: string): { risk: string; uncertainty: string | null } {
  const lower = value.toLowerCase();
  if (lower.includes("opaque") || lower.includes("encoded") || lower.includes("piped-down")) {
    return {
      risk: "Code Dweller cannot clearly classify this command.",
      uncertainty: "It may use shell features that make its effect harder to verify.",
    };
  }
  return { risk: value, uncertainty: null };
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
  const actionClass = str(request.actionClass) ?? request.actionType;
  const risk = plainRisk(str(request.userFacingRisk) ?? MISSING_RISK);

  return {
    title: str(request.userFacingTitle) ?? MISSING_TITLE,
    risk: risk.risk,
    agentIntent: str(request.agentIntent) ?? null,
    assessment: str(request.reason) ?? MISSING_REASON,
    targetDetails: targets.length > 0 ? targets : [{ label: "targetView", value: MISSING_TARGET }],
    verifiedFacts: [
      actionClass ? `Code Dweller classifies this as ${actionClass.replace(/^action:/, "").replace(/-/g, " ")}.` : null,
    ].filter((entry): entry is string => entry !== null),
    uncertainty: risk.uncertainty,
    auditDetails: [
      detail("toolName", request.toolName),
      detail("toolCallId", request.toolCallId),
      detail("actionClass", actionClass),
      detail("actionType", request.actionType),
      // SEC-ORIGIN-001: surface provenance (user gesture vs agent path) so the
      // person approving can see who requested the protected action.
      detail("origin", request.origin),
      detail("requestId", request.requestId),
      detail("rawRisk", request.userFacingRisk),
    ].filter((entry): entry is PermissionPromptDetail => entry !== null),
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
