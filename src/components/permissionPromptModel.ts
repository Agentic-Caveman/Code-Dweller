import type { PermissionDecision } from "../ipc/permissions";
import type { PermissionRequestEvent } from "../stores/permissionStore";
import type { PermissionPromptPresentation } from "../lib/toolTimeline";

export type PermissionPromptDetail = {
  label: string;
  value: string;
  pre?: boolean;
};

// Classifier-owned warning. Present only when the request actually crossed a
// protected/unresolved boundary, so its appearance is itself information.
export type PermissionPromptWarning = {
  title: string;
  body: string;
};

// What checking the standing box would actually grant. A command-scoped grant
// covers one exact command in one exact folder — not the capability — and the
// copy has to distinguish the two.
export type PermissionPromptStanding = {
  label: string | null;
  command: string | null;
  cwd: string | null;
};

export type PermissionPromptView = {
  title: string;
  agentIntentText: string;
  agentIntentAvailable: boolean;
  targetDetails: PermissionPromptDetail[];
  presentation: PermissionPromptPresentation | null;
  technicalDetails: PermissionPromptDetail[];
  warning: PermissionPromptWarning | null;
  standing: PermissionPromptStanding;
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
    ...(Array.isArray(target.affectedPaths) && target.affectedPaths.every((path) => typeof path === "string")
      ? [detail("Affected files", target.affectedPaths.join("\n"), true)]
      : []),
    detail("Planned changes", target.changeSummary, true),
    detail("Runs from", target.cwd),
    detail("Command", target.commandPreview, true),
    detail("url", target.url),
    detail("query", target.query),
    detail("origin", target.origin),
  ].filter((entry): entry is PermissionPromptDetail => entry !== null);
}

function plainRisk(value: string): string {
  const lower = value.toLowerCase();
  if (lower.includes("opaque") || lower.includes("encoded") || lower.includes("piped-down")) {
    return "Code Dweller cannot clearly classify this command.";
  }
  return value;
}

// Fields the modal actually renders and cannot do without. The classifier's own
// `reason` is deliberately absent: the modal no longer shows it anywhere, so its
// absence is not a degraded payload. Neither is a missing agent reason — that
// one is optional by design, and the modal simply drops the row.
export function permissionMissingFields(request: PermissionRequestEvent): string[] {
  const missing: string[] = [];
  if (!str(request.userFacingTitle)) missing.push("userFacingTitle");
  if (!str(request.userFacingRisk)) missing.push("userFacingRisk");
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

  // The concrete action is the title. The backend sends it already tensed for a
  // pending call; the target summary is the same sentence from the timeline
  // builder and stands in for older payloads. The classifier's generic title is
  // the last resort only — for an ordinary request it says nothing the action
  // has not already said.
  const targets = targetDetails(request.targetView);
  const summary = targets.find((entry) => entry.label === "summary")?.value;
  const title =
    str(request.actionLabel) ?? summary ?? str(request.userFacingTitle) ?? MISSING_TITLE;

  // Everything except the summary, which is now the title above — and except
  // anything the title already contains verbatim. "Run cargo test" makes the
  // command row a second printing of the same words; "Search \"todo\" in
  // E:\project" does the same to both the query and the path. The cwd under a
  // Run survives, because the title never carried it. A truncated title fails
  // the containment check and keeps the row, which is the safe direction.
  const details = targets.filter(
    (entry) => entry.label !== "summary" && !title.includes(entry.value),
  );
  const presentation = request.targetView?.presentation ?? null;
  const technicalDetails = presentation
    ? [
        ...details,
        ...(presentation.technicalDetails ?? []).map((entry) => ({
          label: entry.label,
          value: entry.value,
          pre: entry.pre,
        })),
      ]
    : [];

  const agentIntentAvailable =
    bool(request.agentIntentAvailable) ??
    Boolean(str(request.agentIntentText) ?? str(request.agentIntent));
  // No agent reason means no reason row. Nothing is substituted for it: Code
  // Dweller cannot know why the agent asked, and classifier prose is not an
  // answer to that question.
  const agentIntentText = agentIntentAvailable
    ? str(request.agentIntentText) ?? str(request.agentIntent) ?? ""
    : "";

  // Classifier copy is exceptional information. It is rendered only when the
  // classifier actually matched a protected/unresolved boundary; on an ordinary
  // request it would repeat the action in weaker words.
  const warning: PermissionPromptWarning | null = bool(request.protectedBoundary)
    ? {
        title: str(request.userFacingTitle) ?? MISSING_TITLE,
        body: plainRisk(str(request.userFacingRisk) ?? MISSING_ASSESSMENT),
      }
    : null;

  return {
    title,
    agentIntentText,
    agentIntentAvailable: agentIntentAvailable && agentIntentText.length > 0,
    targetDetails: presentation
      ? []
      : details.length > 0
        ? details
        : targets.length > 0
          ? []
          : [{ label: "targetView", value: MISSING_TARGET }],
    presentation,
    technicalDetails,
    warning,
    standing: {
      label: str(request.standingGrant?.label) ?? null,
      command: str(request.standingGrant?.command) ?? null,
      cwd: str(request.standingGrant?.cwd) ?? null,
    },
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
