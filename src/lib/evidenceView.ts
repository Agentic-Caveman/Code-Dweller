/**
 * Context-safe evidence views shared by frontend model/history, timeline, and
 * review surfaces. These are projections of durable evidence, not a second
 * evidence store. `toolCallId` remains the stable citation/retrieval address.
 */

export const EVIDENCE_VIEW_SCHEMA_VERSION = 1 as const;

export type EvidenceViewKind =
  | "exact"
  | "range"
  | "summary"
  | "index"
  | "omitted"
  | "error";

export type EvidenceSourceKind =
  | "toolOutput"
  | "repository"
  | "generatedArtifact"
  | "continuity"
  | "inference"
  | "unknown";

export type EvidenceOmissionReason =
  | "contextBudget"
  | "resultBudget"
  | "userRequested"
  | "redacted"
  | "unavailable"
  | "notApplicable"
  | "unknown";

export type EvidenceErrorKind =
  | "unknownReference"
  | "expired"
  | "incomplete"
  | "outOfRange"
  | "invalidRequest"
  | "readFailed"
  | "parseFailed"
  | "budgetExceeded"
  | "unknown";

export interface EvidenceSourceIdentity {
  sha256: string;
  byteLength: number;
  modifiedAt?: string | null;
}

export interface EvidenceReference {
  toolCallId: string;
  sourceKind: EvidenceSourceKind;
  sessionId?: string;
  sourcePath?: string;
  artifactId?: string;
}

export interface EvidenceTruncation {
  originalBytes?: number;
  returnedBytes?: number;
  omittedBytes?: number;
  originalLines?: number;
  returnedLines?: number;
  omittedLines?: number;
  originalTokens?: number;
  returnedTokens?: number;
  omittedTokens?: number;
  reason?: EvidenceOmissionReason;
}

export interface EvidenceCoverage {
  sourceComplete: boolean;
  selectionComplete: boolean;
  sourceBytes?: number;
  returnedBytes?: number;
  startByte?: number;
  endByteExclusive?: number;
  totalLines?: number;
  startLine?: number;
  endLine?: number;
  totalTokens?: number;
  startToken?: number;
  endTokenExclusive?: number;
  query?: string;
  nextCursor?: string;
  truncation?: EvidenceTruncation;
}

export interface EvidenceNextRequest {
  toolName: string;
  arguments: Record<string, unknown>;
}

export interface EvidenceError {
  kind: EvidenceErrorKind;
  message: string;
}

export interface EvidenceView {
  schemaVersion: number;
  viewKind: EvidenceViewKind;
  toolCallId: string;
  toolName: string;
  source: string;
  sourceKind: EvidenceSourceKind;
  sourcePath?: string;
  contentType?: string;
  sha256?: string;
  sourceIdentity?: EvidenceSourceIdentity;
  reference: EvidenceReference;
  coverage: EvidenceCoverage;
  /** Source-derived content only; summaries and annotations are siblings. */
  content?: unknown | null;
  summary?: string | null;
  nextRequest?: EvidenceNextRequest | null;
  annotations: unknown[];
  omissionReason?: EvidenceOmissionReason | null;
  error?: EvidenceError | null;
}

export function boundedNextRequest(
  toolName: string,
  args: Record<string, unknown>,
): EvidenceNextRequest {
  return { toolName, arguments: args };
}

export function isSourceContentView(view: EvidenceView): boolean {
  return (view.viewKind === "exact" || view.viewKind === "range") && view.content != null;
}

export function isCompleteSourceView(view: EvidenceView): boolean {
  return view.viewKind === "exact" && view.coverage.sourceComplete;
}

export function isCompleteSelectionView(view: EvidenceView): boolean {
  return view.coverage.selectionComplete;
}

export function isGeneratedMetadataView(view: EvidenceView): boolean {
  return view.viewKind === "summary" || view.viewKind === "index";
}

export function canRequestMoreEvidence(view: EvidenceView): boolean {
  return Boolean(view.nextRequest) || Boolean(view.coverage.nextCursor);
}

/** Defensive runtime check for values crossing IPC/session boundaries. */
export function isEvidenceView(value: unknown): value is EvidenceView {
  if (!value || typeof value !== "object") return false;
  const candidate = value as Partial<EvidenceView>;
  return (
    typeof candidate.schemaVersion === "number" &&
    typeof candidate.toolCallId === "string" &&
    typeof candidate.toolName === "string" &&
    typeof candidate.source === "string" &&
    typeof candidate.viewKind === "string" &&
    typeof candidate.coverage === "object" &&
    candidate.coverage !== null &&
    Array.isArray(candidate.annotations)
  );
}

export function coverageLabel(coverage: EvidenceCoverage): string {
  if (coverage.sourceComplete) return "complete source";
  if (coverage.selectionComplete && coverage.query) return `complete selection: ${coverage.query}`;
  if (coverage.selectionComplete) return "complete selected range";
  return "partial source coverage";
}
