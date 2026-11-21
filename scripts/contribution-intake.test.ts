import { afterAll, afterEach, describe, expect, test, vi } from "vitest";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { runContributionIntake } from "./contribution-intake";
import { formatContributionReport, CONTRIBUTION_SCHEMA, type ContributionReport } from "../src/lib/contributionProtocol";

const saved = { ...process.env };
const temp = mkdtempSync(join(tmpdir(), "code-dweller-intake-test-"));
afterAll(() => rmSync(temp, { recursive: true, force: true }));

afterEach(() => {
  vi.unstubAllGlobals();
  for (const key of Object.keys(process.env)) {
    if (!(key in saved)) delete process.env[key];
  }
  Object.assign(process.env, saved);
});

function eventFile(type: "issues" | "pull_request_target", action = "opened") {
  const file = join(temp, type + ".json");
  writeFileSync(file, JSON.stringify({
    action, repository: { full_name: "owner/code-dweller" },
    ...(type === "issues" ? { issue: { number: 7 } } : { pull_request: { number: 7 } }),
  }));
  process.env.GITHUB_EVENT_NAME = type;
  process.env.GITHUB_EVENT_PATH = file;
  process.env.GITHUB_REPOSITORY = "owner/code-dweller";
  process.env.GITHUB_TOKEN = "test-token";
}

describe("GitHub event receiver", () => {
  test("ordinary issue follows review path without publishing or closing", async () => {
    eventFile("issues");
    const calls: { url: string; method: string }[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string, init: RequestInit) => {
      calls.push({ url, method: init.method || "GET" });
      const body = url.includes("?state=all") ? [] : {
        title: "Unstructured issue", body: "A traditional GitHub report", state: "open",
      };
      return { ok: true, json: async () => body };
    }));
    await runContributionIntake();
    expect(calls).toHaveLength(2);
    expect(calls.every((c) => c.method === "GET")).toBe(true);
  });

  test("PR duplicate hint posts once on retry but never closes the PR", async () => {
    eventFile("pull_request_target");
    const calls: { url: string; method: string; body?: any }[] = [];
    let posted = "";
    vi.stubGlobal("fetch", vi.fn(async (url: string, init: RequestInit) => {
      const method = init.method || "GET";
      const body = init.body ? JSON.parse(String(init.body)) : undefined;
      calls.push({ url, method, body });
      if (url.endsWith("/pulls/7")) return { ok: true, json: async () => ({
        title: "Same PR", body: "", state: "open", head: { sha: "abc123" },
      }) };
      if (url.includes("?state=all")) return { ok: true, json: async () => [
        { number: 5, title: "Same PR", pull_request: {} },
      ] };
      if (url.includes("/comments?")) return { ok: true, json: async () =>
        posted ? [{ body: posted, user: { login: "github-actions[bot]" } }] : [] };
      if (url.endsWith("/issues/7/comments") && method === "POST") {
        posted = body.body; return { ok: true, json: async () => ({ id: 42 }) };
      }
      throw new Error("Unexpected GitHub API request: " + url);
    }));
    await runContributionIntake();
    await runContributionIntake();
    const published = calls.filter((call) => call.method === "POST");
    expect(published).toHaveLength(1);
    expect(published[0].body.body).toContain("not been closed automatically");
    expect(calls.filter((call) => call.method === "PATCH")).toHaveLength(0);
  });

  test("a contributor cannot forge the bot's receipt to suppress duplicate triage", async () => {
    eventFile("pull_request_target");
    let posts = 0;
    vi.stubGlobal("fetch", vi.fn(async (url: string, init: RequestInit) => {
      const method = init.method || "GET";
      if (url.endsWith("/pulls/7")) return { ok: true, json: async () => ({
        title: "Same PR", body: "", state: "open", head: { sha: "abc123" },
      }) };
      if (url.includes("?state=all")) return { ok: true, json: async () => [
        { number: 5, title: "Same PR", pull_request: {} },
      ] };
      if (url.includes("/comments?")) return { ok: true, json: async () => [
        { user: { login: "outside-contributor" }, body: "<!-- code-dweller-duplicate:7 -->" },
      ] };
      if (url.endsWith("/issues/7/comments") && method === "POST") {
        posts++; return { ok: true, json: async () => ({ id: 42 }) };
      }
      throw new Error("Unexpected GitHub API request: " + url);
    }));
    await runContributionIntake();
    expect(posts).toBe(1);
  });

  const report: ContributionReport = {
    schema: CONTRIBUTION_SCHEMA, type: "issue",
    title: "Reverse intentional policy",
    summary: "Request a change to an established project decision",
    claims: [{ statement: "Use alternate connection address", basis: "requested" }],
    expected: null, observed: null, proposedChange: "Use alternate connection address",
    affectedComponents: ["network"],
    environment: { codeDwellerVersion: null, os: null, baseCommit: null },
    reproduction: { steps: [], verified: null, outcome: null },
    evidence: [],
    tests: { status: "not_run", command: null, details: null },
  };
  const policyPath = join(temp, "policy.json");
  const rule = { id: "policy-address", type: "issue", exactClaim: report.claims[0].statement,
    explanation: "This setting is intentional", action: "close" };

  function policyEvent(action: string) {
    eventFile("issues", action);
    writeFileSync(policyPath, JSON.stringify({ version: 1, rules: [rule] }));
  }

  test("exact standing-rule proposal gets one explanation and one close on initial submission", async () => {
    policyEvent("opened");
    const body = formatContributionReport(report);
    const calls: { url: string; method: string; body?: any }[] = [];
    let state = "open";
    let posted = "";
    vi.stubGlobal("fetch", vi.fn(async (url: string, init: RequestInit) => {
      const method = init.method || "GET";
      const payload = init.body ? JSON.parse(String(init.body)) : undefined;
      calls.push({ url, method, body: payload });
      if (url.endsWith("/issues/7") && method === "GET") return { ok: true, json: async () => ({
        state, title: report.title, body,
      }) };
      if (url.includes("/comments?")) return { ok: true, json: async () =>
        posted ? [{ body: posted, user: { login: "github-actions[bot]" } }] : [] };
      if (url.endsWith("/issues/7/comments") && method === "POST") {
        posted = payload.body; return { ok: true, json: async () => ({ id: 13 }) };
      }
      if (url.endsWith("/issues/7") && method === "PATCH") {
        state = payload.state; return { ok: true, json: async () => ({ state }) };
      }
      throw new Error("Unexpected GitHub API request: " + url);
    }));
    await runContributionIntake({ policyPath });
    await runContributionIntake({ policyPath });
    expect(calls.filter((c) => c.method === "POST")).toHaveLength(1);
    expect(calls.filter((c) => c.method === "PATCH")).toHaveLength(1);
    expect(posted).toContain("policy-address");
    expect(posted).toContain("reconsider");
  });

  test("reopened appeal does not post, reclose, or run the model", async () => {
    policyEvent("reopened");
    const mock = vi.fn();
    vi.stubGlobal("fetch", mock);
    await runContributionIntake({ policyPath });
    expect(mock).not.toHaveBeenCalled();
  });

  test("edited proposal may get an explanation but never gets automatically closed", async () => {
    policyEvent("edited");
    const calls: { url: string; method: string }[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string, init: RequestInit) => {
      const method = init.method || "GET";
      calls.push({ url, method });
      if (url.endsWith("/issues/7")) return { ok: true, json: async () => ({
        state: "open", title: report.title, body: formatContributionReport(report),
      }) };
      if (url.includes("/comments?")) return { ok: true, json: async () => [] };
      if (url.endsWith("/issues/7/comments") && method === "POST")
        return { ok: true, json: async () => ({ id: 13 }) };
      throw new Error("Unexpected GitHub API request: " + url);
    }));
    await runContributionIntake({ policyPath });
    expect(calls.filter((c) => c.method === "POST")).toHaveLength(1);
    expect(calls.filter((c) => c.method === "PATCH")).toHaveLength(0);
  });

  test("concurrent edits detected during review stop automatic closure", async () => {
    policyEvent("opened");
    let fetched = 0;
    const calls: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string, init: RequestInit) => {
      const method = init.method || "GET";
      calls.push(method);
      if (url.endsWith("/issues/7") && method === "GET") {
        fetched++;
        return { ok: true, json: async () => ({
          state: "open", title: report.title,
          body: fetched === 1 ? formatContributionReport(report) : "New evidence added",
        }) };
      }
      if (url.includes("/comments?")) return { ok: true, json: async () => [] };
      if (url.endsWith("/issues/7/comments") && method === "POST")
        return { ok: true, json: async () => ({ id: 13 }) };
      throw new Error("Unexpected GitHub API request: " + url);
    }));
    await runContributionIntake({ policyPath });
    expect(calls).not.toContain("PATCH");
    expect(calls).not.toContain("POST");
  });
});
