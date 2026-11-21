import { createHash } from "node:crypto";
import {
  formatContributionReport,
  parseContributionMetadata,
  type ContributionKind,
  type ContributionReport,
} from "./contributionProtocol";

/** Repository-owned decisions only. Nothing in an incoming report can define these. */
export interface MaintainerRule {
  id: string;
  type: ContributionKind | "both";
  exactClaim: string;
  explanation: string;
  action: "comment" | "close";
}

export interface MaintainerPolicy {
  version: 1;
  rules: MaintainerRule[];
}

export interface IncomingContribution {
  repository: string;
  number: number;
  type: ContributionKind;
  title: string;
  body: string;
  revision: string;
}

export type IntakeDecision =
  | { type: "policy_conflict"; ruleId: string; action: "comment" | "close"; explanation: string; report: ContributionReport | null }
  | { type: "needs_review"; report: ContributionReport | null };

const normalize = (s: string) => s.trim().replace(/\s+/g, " ").toLowerCase();
const safeId = (id: string) => /^[a-z0-9][a-z0-9-_]{0,63}$/.test(id);

export function validateMaintainerPolicy(input: unknown): MaintainerPolicy {
  if (!input || typeof input !== "object") throw new Error("Invalid maintainer policy");
  const policy = input as Partial<MaintainerPolicy>;
  if (policy.version !== 1 || !Array.isArray(policy.rules)) throw new Error("Unsupported maintainer policy");
  const seen = new Set<string>();
  for (const rule of policy.rules) {
    if (!rule || !safeId(rule.id) || seen.has(rule.id) ||
      !["issue", "pull_request", "both"].includes(rule.type) ||
      !["comment", "close"].includes(rule.action) ||
      typeof rule.exactClaim !== "string" || !rule.exactClaim.trim() ||
      typeof rule.explanation !== "string" || !rule.explanation.trim()) {
      throw new Error("Invalid or duplicate maintainer rule");
    }
    seen.add(rule.id);
  }
  return policy as MaintainerPolicy;
}

/** No model-semantic judgments at this stage. Exact-match rules are provable. */
export function decideIntake(contribution: IncomingContribution, policy: MaintainerPolicy): IntakeDecision {
  const report = parseContributionMetadata(contribution.body);
  if (report?.type !== contribution.type) return { type: "needs_review", report: null };
  // Exact-match closure applies only to a standalone, matching proposal with
  // no reproduction/evidence demanding investigation. Mixed contributions,
  // independently gathered evidence and title inconsistencies always escalate.
  const eligibleForFastDecision = report.title.trim() === contribution.title.trim() &&
    // A contributor's optional machine fields can contradict their prose.
    // Do not use those fields for automatic rejection unless the complete
    // human-readable document matches the canonical dual-format rendering.
    contribution.body === formatContributionReport(report) &&
    report.claims.length === 1 && report.claims[0].basis === "requested" &&
    report.evidence.length === 0 &&
    report.reproduction.steps.length === 0 &&
    report.expected === null && report.observed === null &&
    (report.proposedChange === null ||
      normalize(report.proposedChange) === normalize(report.claims[0].statement));
  if (!eligibleForFastDecision) return { type: "needs_review", report };
  const claims = report.claims.map((claim) => normalize(claim.statement));
  for (const rule of policy.rules) {
    if (rule.type !== "both" && rule.type !== contribution.type) continue;
    if (claims.includes(normalize(rule.exactClaim))) {
      return {
        type: "policy_conflict",
        ruleId: rule.id,
        action: rule.action,
        explanation: rule.explanation,
        report,
      };
    }
  }
  return { type: "needs_review", report };
}

export function intakeMarker(contribution: IncomingContribution): string {
  const digest = createHash("sha256").update(JSON.stringify([
    contribution.repository, contribution.number, contribution.type,
    contribution.title, contribution.body, contribution.revision,
  ])).digest("hex");
  return `<!-- code-dweller-intake:${digest} -->`;
}

export function friendlyPolicyResponse(decision: Extract<IntakeDecision, {type: "policy_conflict"}>, marker: string): string {
  return [
    "Thank you for taking the time to contribute to Code Dweller.",
    "",
    `This proposal conflicts with an established project decision (**${decision.ruleId}**): ${decision.explanation}`,
    "",
    "If you believe the rule is being applied incorrectly, please reply with the relevant exception or new evidence; a maintainer can reconsider it.",
    "",
    marker,
  ].join("\n");
}
