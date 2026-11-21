import { beforeEach, expect, mock, test } from "bun:test";
import { stdoutRedirectTargets } from "./completedShellDocuments";

const ROOT = "E:/sample_project/the_cave";
const REPORT = ROOT + "/reload_recovery_test/combined.md";
const SESSION = "sess-reloaded-shell";
const calls: string[] = [];
const allowed = new Set<string>([REPORT.toLowerCase()]);
const ipc = await import("../ipc/codeMode");
mock.module("../ipc/codeMode", () => ({
  ...ipc,
  codeModeReadOutputArtifact: async (path: string, sessionId: string) => {
    calls.push(sessionId + "|" + path);
    if (sessionId !== SESSION || !allowed.has(path.replace(/\\/g, "/").toLowerCase())) {
      throw new Error("not an authorized or existing document");
    }
    return { path, content: "# Aurelia\n\n# Nym\n\n# Vesper", tooLarge: false };
  },
}));

const { verifiedCompletedShellDocuments } = await import("./completedShellDocuments");
const { publishCompletedShellDocumentArtifacts } = await import("./completedDocumentDelivery");
const { findPresentedDocumentArtifact } = await import("./presentedArtifactNavigation");
const { planProjectionForSession, usePlanArtifactStore } = await import("../stores/planArtifactStore");
const quote = String.fromCharCode(96);
const answer = "Created the_cave/reload_recovery_test/ with: " + quote + "combined.md" + quote;

function savedRun() {
  const shell = (command: string) => ({
    toolName: "run_command", status: "success",
    target: { cwd: ROOT, commandPreview: command, summary: "Ran " + command },
  });
  return [{
    role: "assistant", status: "ready", content: answer,
    toolTimeline: { items: [{ kind: "toolGroup", tools: [
      shell("cat reload_recovery_test/aurelia.md reload_recovery_test/nym.md reload_recovery_test/vesper.md > reload_recovery_test/combined.md"),
      shell("printf '%s' '>' > reload_recovery_test/nonexistent.md"),
    ] }] },
  }] as never;
}

beforeEach(() => {
  calls.length = 0;
  allowed.clear();
  allowed.add(REPORT.toLowerCase());
  usePlanArtifactStore.setState({ projections: {}, activeProjectionBySession: {} });
});

test("shell receipt ignores quoted >, stderr, and parent traversal", () => {
  expect(stdoutRedirectTargets("printf '%s' 'not > a.md' > folder/combined.md")).toEqual(["folder/combined.md"]);
  expect(stdoutRedirectTargets("cat a.md b.md > folder/result.md")).toEqual(["folder/result.md"]);
  expect(stdoutRedirectTargets("cat a.md; ls")).toEqual([]);
  expect(stdoutRedirectTargets("printf hello > ../secret.md")).toEqual([]);
  expect(stdoutRedirectTargets("echo hello 2> stderr.md")).toEqual([]);
});

test("a completed real shell run restores its verified combined document and repairs its link", async () => {
  const messages = savedRun();
  expect(await verifiedCompletedShellDocuments(SESSION, messages, ROOT)).toEqual([REPORT]);
  await publishCompletedShellDocumentArtifacts(SESSION, messages, answer,
    "presented_created_documents", ROOT, true);
  const projection = planProjectionForSession(usePlanArtifactStore.getState(), SESSION);
  expect(projection.createdPaths).toEqual([REPORT]);
  expect(projection.deliverables.map((a) => a.path)).toEqual([REPORT]);
  expect(projection.activeArtifactKey).toBe("file:" + REPORT);
  expect(findPresentedDocumentArtifact(SESSION, "combined.md", ROOT)?.path).toBe(REPORT);
  expect(projection.artifactFocusNonce).toBe(0);
});

test("normal completion opens artifact once, while a foreign project can't steal its basename", async () => {
  const messages = savedRun();
  await publishCompletedShellDocumentArtifacts(SESSION, messages, answer,
    "presented_created_documents", ROOT);
  const projection = planProjectionForSession(usePlanArtifactStore.getState(), SESSION);
  expect(projection.activeArtifactKey).toBe("file:" + REPORT);
  expect(projection.artifactFocusNonce).toBe(1);
  await publishCompletedShellDocumentArtifacts(SESSION, messages, answer,
    "presented_created_documents", ROOT);
  expect(planProjectionForSession(usePlanArtifactStore.getState(), SESSION).artifactFocusNonce).toBe(1);
  expect(findPresentedDocumentArtifact(SESSION, "combined.md", "E:/other_project")).toBeNull();
});

test("truncated multi-write command presents all four real files when backend confirms each sibling", async () => {
  const root = ROOT + "/reload_recovery_test/";
  const filenames = ["auralis.md", "bronthe.md", "cindervale.md", "planets_combined.md"];
  for (const filename of filenames) allowed.add((root + filename).toLowerCase());
  const answer = "Created the_cave/reload_recovery_test/ with: " + filenames.map((name) => quote + name + quote).join(", ");
  const clipped = "mkdir -p reload_recovery_test && printf '# Auralis\\n' > reload_recovery_test/auralis.md && printf '# Bronthe'";
  const commands = [
    { toolName: "run_command", status: "success", target: { cwd: ROOT, commandPreview: clipped } },
    { toolName: "run_command", status: "success", target: { cwd: ROOT,
      commandPreview: "cat reload_recovery_test/auralis.md > reload_recovery_test/planets_combined.md && printf 'rest truncated'" } },
  ];
  const messages = [{ role: "assistant", status: "ready", content: answer,
    toolTimeline: { items: [{ kind: "toolGroup", tools: commands }] } }] as never;
  const verified = await verifiedCompletedShellDocuments(SESSION, messages, ROOT, answer);
  expect(new Set(verified.map((path) => path.toLowerCase()))).toEqual(new Set(filenames.map((name) => (root + name).toLowerCase())));
  await publishCompletedShellDocumentArtifacts(SESSION, messages, answer, "presented_created_documents", ROOT, true);
  const projection = planProjectionForSession(usePlanArtifactStore.getState(), SESSION);
  expect(new Set(projection.deliverables.map((artifact) => artifact.filename))).toEqual(new Set(filenames));
  expect(findPresentedDocumentArtifact(SESSION, "bronthe.md", ROOT)?.path.toLowerCase()).toBe((root + "bronthe.md").toLowerCase());
  expect(projection.artifactFocusNonce).toBe(0);
});

test("an unverified filename in the answer cannot become an artifact", async () => {
  const answer = "Created " + quote + "combined.md" + quote + " and " + quote + "missing.md" + quote;
  await publishCompletedShellDocumentArtifacts(SESSION, savedRun(), answer, "presented_created_documents", ROOT);
  const projection = planProjectionForSession(usePlanArtifactStore.getState(), SESSION);
  expect(projection.deliverables.map((item) => item.filename)).toEqual(["combined.md"]);
  expect(findPresentedDocumentArtifact(SESSION, "missing.md", ROOT)).toBeNull();
});
