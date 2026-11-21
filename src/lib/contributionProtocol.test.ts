import { describe, expect, test } from "vitest";
import {
  CONTRIBUTION_SCHEMA,
  formatContributionReport,
  isContributionReport,
  parseContributionMetadata,
  type ContributionReport,
} from "./contributionProtocol";

const report: ContributionReport = {
  schema: CONTRIBUTION_SCHEMA,
  type: "issue",
  title: "Background task remains running after process exit",
  summary: "Task state does not settle after the command finishes.",
  claims: [{ statement: "The UI continues to show running", basis: "observed" }],
  expected: "Completed after exit", observed: "Still running",
  proposedChange: null, affectedComponents: ["background commands"],
  environment: { codeDwellerVersion: null, os: "Windows", baseCommit: null },
  reproduction: { steps: ["Run a finite command", "Inspect the task state"], verified: null, outcome: null },
  evidence: [{ kind: "trace", summary: "Execution trace", locator: null, verified: null }],
  tests: { status: "not_run", command: null, details: null },
};

describe("Code Dweller contribution protocol", () => {
  test("round-trips readable Markdown and metadata without granting truth authority", () => {
    const body = formatContributionReport(report);
    expect(body).toContain("## Summary");
    expect(body).toContain("Sender-reported verification: Not established");
    expect(parseContributionMetadata(body)).toEqual(report);
  });

  test("ordinary issues and invalid JSON are accepted as unstructured input", () => {
    expect(parseContributionMetadata("Found a bug")).toBeNull();
    expect(parseContributionMetadata("<!-- code-dweller-contribution:v1 -->\n```json\n{broken}\n```")).toBeNull();
    expect(parseContributionMetadata(formatContributionReport(report).replace(CONTRIBUTION_SCHEMA, "arbitrary/v9"))).toBeNull();
  });

  test("refuses duplicate metadata blocks, oversized bodies and incomplete schemas", () => {
    const body = formatContributionReport(report);
    expect(parseContributionMetadata(body + "\n" + body)).toBeNull();
    expect(parseContributionMetadata("x".repeat(64 * 1024 + 1))).toBeNull();
    expect(isContributionReport({ schema: CONTRIBUTION_SCHEMA, type: "issue" })).toBe(false);
    expect(() => formatContributionReport({ ...report, title: "" })).toThrow();
  });

  test("null evidence remains null and does not become a fabricated verification", () => {
    const parsed = parseContributionMetadata(formatContributionReport(report));
    expect(parsed?.reproduction.verified).toBeNull();
    expect(parsed?.evidence[0].verified).toBeNull();
  });
});
