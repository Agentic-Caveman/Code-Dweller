import { describe, expect, test } from "vitest";
import { decideIntake, friendlyPolicyResponse, intakeMarker, validateMaintainerPolicy } from "./contributionIntake";
import { CONTRIBUTION_SCHEMA, formatContributionReport, type ContributionReport } from "./contributionProtocol";

const report: ContributionReport = {
  schema: CONTRIBUTION_SCHEMA, type: "issue", title: "Change network setting", summary: "Propose a different endpoint",
  claims: [{ statement: "Switch the reserved address from 0.0.0.0 to 127.0.0.1", basis: "requested" }],
  expected: null, observed: null,
  proposedChange: "Switch the reserved address from 0.0.0.0 to 127.0.0.1",
  affectedComponents: ["network"], environment: { codeDwellerVersion: null, os: null, baseCommit: null },
  reproduction: { steps: [], verified: null, outcome: null }, evidence: [],
  tests: { status: "not_run", command: null, details: null },
};
const base = { repository: "owner/code-dweller", number: 19, type: "issue" as const, title: report.title, body: formatContributionReport(report), revision: "2026-10-30T12:00:00Z" };
const policy = validateMaintainerPolicy({ version: 1, rules: [{
  id: "network-rule", type: "issue", exactClaim: report.claims[0].statement,
  explanation: "The address selection is intentional.", action: "close",
}] });

describe("receiving contribution decisions", () => {
  test("can immediately reject an exact standing-rule contradiction with explanation", () => {
    const result = decideIntake(base, policy);
    expect(result.type).toBe("policy_conflict");
    if (result.type === "policy_conflict") {
      expect(result.action).toBe("close");
      expect(friendlyPolicyResponse(result, intakeMarker(base))).toContain("network-rule");
      expect(friendlyPolicyResponse(result, intakeMarker(base))).toContain("reconsider");
    }
  });
  test("unknown proposals and ordinary GitHub issues never get auto-closed", () => {
    expect(decideIntake({ ...base, body: "Regular old issue" }, policy).type).toBe("needs_review");
    expect(decideIntake({ ...base, body: formatContributionReport({ ...report, claims: [] }) }, policy).type).toBe("needs_review");
    expect(decideIntake({ ...base, type: "pull_request" }, policy).type).toBe("needs_review");
    expect(decideIntake({
      ...base,
      body: base.body.replace("## Summary", "## A different description"),
    }, policy).type).toBe("needs_review");
    expect(decideIntake({
      ...base,
      body: formatContributionReport({
        ...report,
        claims: [{ ...report.claims[0], basis: "observed" }],
      }),
    }, policy).type).toBe("needs_review");
    expect(decideIntake({
      ...base,
      body: formatContributionReport({
        ...report,
        expected: "A separate failing behavior",
      }),
    }, policy).type).toBe("needs_review");
    expect(decideIntake({ ...base, title: "Unrelated title" }, policy).type).toBe("needs_review");
    expect(decideIntake({ ...base, body: formatContributionReport({ ...report,
      evidence: [{ kind: "test", summary: "Regression", locator: null, verified: true }],
    }) }, policy).type).toBe("needs_review");
    expect(decideIntake({ ...base, body: formatContributionReport({ ...report,
      claims: [...report.claims, { statement: "Additional unrelated bug", basis: "observed" }],
    }) }, policy).type).toBe("needs_review");
  });
  test("stable digest changes with edits but remains identical on duplicate deliveries", () => {
    expect(intakeMarker(base)).toBe(intakeMarker({ ...base }));
    expect(intakeMarker(base)).not.toBe(intakeMarker({ ...base, body: base.body + "edited" }));
  });
  test("policy validation prevents duplicate rule identifiers and unsupported actions", () => {
    expect(() => validateMaintainerPolicy({ version: 1, rules: [{ ...policy.rules[0], action: "merge" }] })).toThrow();
    expect(() => validateMaintainerPolicy({ version: 1, rules: [policy.rules[0], policy.rules[0]] })).toThrow();
  });
});
