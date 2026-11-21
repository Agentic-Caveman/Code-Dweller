import { test, expect } from "bun:test";
import fs from "node:fs/promises";
import path from "node:path";
import { createViteSessionDiagnostics } from "../scripts/lib/vite-session-diagnostics.mjs";

test("normal reads emit no diagnostics; native failures capture matching Vite activity once", async () => {
  const parent = path.resolve("src-tauri/target/vite-session-diagnostics-tests");
  await fs.mkdir(parent, { recursive: true });
  const root = await fs.mkdtemp(path.join(parent, "fixture-"));
  const reader = createViteSessionDiagnostics(root);
  const stop = await reader.watchFailures();
  try {
    const target = path.join(root, "sessions", "sess-test.json");
    await fs.mkdir(path.dirname(target));
    await fs.writeFile(target, '{"revision":7}');
    expect(JSON.parse(await reader.read(target, { url: "/__codedweller/session/sess-test?ignored=secret", headers: { "user-agent": "test-client" } })).revision).toBe(7);
    const report = path.join(root, "logs", "vite-session-persistence-failures.jsonl");
    expect(await fs.stat(report).catch(() => null)).toBeNull();
    const event = { type: "sessionPersistenceFailed", attemptId: "failure-test", dataRoot: root, target, pid: 123, timestamp: new Date().toISOString() };
    const malformed = JSON.stringify({ type: "sessionPersistenceFailed", attemptId: "invalid", dataRoot: root, target: {} });
    await fs.writeFile(path.join(root, "logs", "session-persistence-failures.jsonl"), `null\n${malformed}\n${JSON.stringify(event)}\n${JSON.stringify(event)}\n`);
    let text = "";
    const deadline = Date.now() + 3000;
    while (!text && Date.now() < deadline) {
      text = await fs.readFile(report, "utf8").catch(() => "");
      if (!text) await new Promise(resolve => setTimeout(resolve, 10));
    }
    const lines = text.trim().split("\n"); expect(lines).toHaveLength(1);
    const record = JSON.parse(lines[0]);
    expect(record.attemptId).toBe("failure-test");
    expect(record.pid).toBe(process.pid);
    expect(record.recentReads[0].endpoint).toBe("/__codedweller/session/sess-test");
    expect(record.recentReads[0].userAgent).toBe("test-client");
    expect(record.recentReads[0].path).toBe(target);
    expect(record.recentReads[0].completedAt).toBeDefined();
    expect(text).not.toContain('"revision":7');
    await expect(reader.read(path.join(root, "sessions", "missing.json"))).rejects.toThrow();
  } finally {
    stop();
    if (!root.startsWith(parent + path.sep)) throw new Error("unsafe fixture cleanup");
    await fs.rm(root, { recursive: true, force: true });
  }
});
