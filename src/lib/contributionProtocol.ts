/**
 * Code Dweller's own issue/PR submission format. This is a transport contract,
 * not a certificate of truth: every sender-provided claim and "verified" flag
 * remains untrusted until the receiving maintainer independently checks it.
 */
export const CONTRIBUTION_SCHEMA = "code-dweller.contribution/v1" as const;
export const CONTRIBUTION_MARKER = "<!-- code-dweller-contribution:v1 -->";
export const MAX_CONTRIBUTION_BODY_BYTES = 64 * 1024;

export type ContributionKind = "issue" | "pull_request";
export type ContributionClaimBasis = "observed" | "inferred" | "requested";
export type ContributionTestStatus = "passed" | "failed" | "partial" | "not_run";

export interface ContributionReport {
  schema: typeof CONTRIBUTION_SCHEMA;
  type: ContributionKind;
  title: string;
  summary: string;
  claims: { statement: string; basis: ContributionClaimBasis }[];
  expected: string | null;
  observed: string | null;
  proposedChange: string | null;
  affectedComponents: string[];
  environment: {
    codeDwellerVersion: string | null;
    os: string | null;
    baseCommit: string | null;
  };
  reproduction: {
    steps: string[];
    /** Sender-reported, NOT receiver-attested. Null means not established. */
    verified: boolean | null;
    outcome: string | null;
  };
  evidence: {
    kind: "test" | "log" | "diff" | "trace" | "reference";
    summary: string;
    locator: string | null;
    /** Sender-reported, NOT receiver-attested. */
    verified: boolean | null;
  }[];
  tests: { status: ContributionTestStatus; command: string | null; details: string | null };
}

const basis = new Set<ContributionClaimBasis>(["observed", "inferred", "requested"]);
const evidenceKinds = new Set<ContributionReport["evidence"][number]["kind"]>([
  "test", "log", "diff", "trace", "reference",
]);
const testStatuses = new Set<ContributionTestStatus>(["passed", "failed", "partial", "not_run"]);
const text = (value: unknown): value is string => typeof value === "string";
const optionalText = (value: unknown): value is string | null => value === null || text(value);
const optionalTruth = (value: unknown): value is boolean | null => value === null || typeof value === "boolean";
const object = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);
const stringArray = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every(text);

/** Shallow + field-aware parsing, intentionally rejecting incomplete metadata. */
export function isContributionReport(value: unknown): value is ContributionReport {
  if (!object(value) || value.schema !== CONTRIBUTION_SCHEMA ||
      !["issue", "pull_request"].includes(String(value.type)) ||
      !text(value.title) || !value.title.trim() ||
      !text(value.summary) || !value.summary.trim() ||
      !optionalText(value.expected) || !optionalText(value.observed) ||
      !optionalText(value.proposedChange) ||
      !stringArray(value.affectedComponents) ||
      !Array.isArray(value.claims) ||
      !value.claims.every((claim: unknown) => object(claim) && text(claim.statement) &&
        basis.has(claim.basis as ContributionClaimBasis)) ||
      !object(value.environment) ||
      !optionalText(value.environment.codeDwellerVersion) ||
      !optionalText(value.environment.os) ||
      !optionalText(value.environment.baseCommit) ||
      !object(value.reproduction) ||
      !stringArray(value.reproduction.steps) ||
      !optionalTruth(value.reproduction.verified) ||
      !optionalText(value.reproduction.outcome) ||
      !Array.isArray(value.evidence) ||
      !value.evidence.every((item: unknown) => object(item) &&
        evidenceKinds.has(item.kind as ContributionReport["evidence"][number]["kind"]) &&
        text(item.summary) && optionalText(item.locator) && optionalTruth(item.verified)) ||
      !object(value.tests) ||
      !testStatuses.has(value.tests.status as ContributionTestStatus) ||
      !optionalText(value.tests.command) || !optionalText(value.tests.details)) {
    return false;
  }
  return true;
}

const show = (value: string | null) => value?.trim() || "Not provided";
const bullets = (items: string[]) => items.length
  ? items.map((item) => `- ${item}`).join("\n") : "- Not provided";

/** Render a normal GitHub report plus a predictable receiver-readable block. */
export function formatContributionReport(report: ContributionReport): string {
  if (!isContributionReport(report)) throw new Error("Invalid Code Dweller contribution report");
  const markdown = [
    `## Summary\n${report.summary}`,
    `## Claims (sender-provided)\n${bullets(report.claims.map((claim) =>
      `[${claim.basis}] ${claim.statement}`))}`,
    `## Expected behavior\n${show(report.expected)}`,
    `## Observed behavior\n${show(report.observed)}`,
    `## Proposed change\n${show(report.proposedChange)}`,
    `## Affected components\n${bullets(report.affectedComponents)}`,
    `## Environment\n- Code Dweller: ${show(report.environment.codeDwellerVersion)}\n- OS: ${show(report.environment.os)}\n- Base commit: ${show(report.environment.baseCommit)}`,
    `## Reproduction\n${bullets(report.reproduction.steps)}\n\nSender-reported verification: ${report.reproduction.verified === null ? "Not established" : report.reproduction.verified ? "Yes" : "No"}\nOutcome: ${show(report.reproduction.outcome)}`,
    `## Evidence (sender-provided)\n${bullets(report.evidence.map((entry) =>
      `[${entry.kind}] ${entry.summary} — ${show(entry.locator)} (sender-verified: ${entry.verified === null ? "unknown" : entry.verified ? "yes" : "no"})`))}`,
    `## Tests\nStatus: ${report.tests.status}\nCommand: ${show(report.tests.command)}\nDetails: ${show(report.tests.details)}`,
  ].join("\n\n");
  const body = `${markdown}\n\n${CONTRIBUTION_MARKER}\n\`\`\`json\n${JSON.stringify(report, null, 2)}\n\`\`\``;
  if (new TextEncoder().encode(body).length > MAX_CONTRIBUTION_BODY_BYTES) {
    throw new Error("Contribution report exceeds the 64 KiB submission limit");
  }
  return body;
}

/**
 * Safe receiver parser: malformed, oversized, duplicate, or unsupported blocks
 * are treated as ordinary unstructured submissions, never as authority.
 */
export function parseContributionMetadata(body: string): ContributionReport | null {
  if (new TextEncoder().encode(body).length > MAX_CONTRIBUTION_BODY_BYTES) return null;
  const first = body.indexOf(CONTRIBUTION_MARKER);
  if (first < 0 || body.indexOf(CONTRIBUTION_MARKER, first + CONTRIBUTION_MARKER.length) >= 0) return null;
  const tail = body.slice(first + CONTRIBUTION_MARKER.length);
  const match = /^\s*```json\r?\n([\s\S]*?)\r?\n```\s*$/.exec(tail);
  if (!match) return null;
  try {
    const parsed: unknown = JSON.parse(match[1]);
    return isContributionReport(parsed) ? parsed : null;
  } catch {
    return null;
  }
}
