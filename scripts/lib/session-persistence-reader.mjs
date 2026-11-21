// Runs the real Vite configuration and HTTP handlers. No custom file-opening flags.
import { createServer } from "vite";
import { createInterface } from "node:readline";
import fs from "node:fs/promises";
import { realpathSync } from "node:fs";
import { resolve, relative, isAbsolute } from "node:path";
import assert from "node:assert/strict";
const [root, id, mode] = process.argv.slice(2);
const allowed = realpathSync(resolve("src-tauri/target/session-persistence-tests"));
const actual = realpathSync(root);
const inside = relative(allowed, actual);
assert.ok(!inside.startsWith("..") && !isAbsolute(inside));
assert.equal(process.env.CODE_DWELLER_APP_DATA_ROOT, root);
const deadline = setTimeout(() => process.exit(124), 45_000);
let server;
try {
  server = await createServer({ configFile: resolve("vite.config.ts"), cacheDir: resolve(root, "vite-cache"),
    server: { host: "127.0.0.1", port: 0, strictPort: false, open: false, hmr: false, watch: null },
    optimizeDeps: { noDiscovery: true, include: [], entries: [] }, logLevel: "error" });
  await server.listen();
  const port = server.httpServer.address().port;
  console.log(`VITE_READY ${JSON.stringify({ pid: process.pid, runtime: process.version, port, dataRoot: root })}`);
  const input = createInterface({ input: process.stdin });
  await new Promise(resolve => input.once("line", resolve));
  let reads = 0;
  if (mode === "idle") await new Promise(resolve => setTimeout(resolve, 10_000));
  else await Promise.all([0, 1].map(async () => {
    for (let index = 0; index < 60; index++) {
      const response = await fetch(`http://127.0.0.1:${port}/__codedweller/session/${id}`, { signal: AbortSignal.timeout(5000) });
      assert.equal(response.status, 200);
      assert.equal((await response.json()).sessionId, id); reads++;
      await new Promise(resolve => setTimeout(resolve, 50));
    }
  }));
  console.log(`VITE_DONE ${JSON.stringify({ reads, mode })}`);
  await new Promise(resolve => input.once("line", resolve)); input.close();
  const finalResponse = await fetch(`http://127.0.0.1:${port}/__codedweller/session/${id}`, { signal: AbortSignal.timeout(5000) });
  assert.equal(finalResponse.status, 200);
  const finalSession = await finalResponse.json();
  const catalogResponse = await fetch(`http://127.0.0.1:${port}/__codedweller/session-list`, { signal: AbortSignal.timeout(5000) });
  assert.equal(catalogResponse.status, 200);
  const catalog = await catalogResponse.json();
  const logs = {};
  for (const name of ["session-persistence-failures.jsonl", "vite-session-persistence-failures.jsonl"]) {
    const text = await fs.readFile(resolve(root, "logs", name), "utf8").catch(error => { if (error.code === "ENOENT") return ""; throw error; });
    logs[name] = text.trim() ? text.trim().split("\n").map(line => JSON.parse(line)) : [];
  }
  console.log(`VITE_FINAL ${JSON.stringify({ sessionId: finalSession.sessionId, revision: finalSession.revision, title: finalSession.title, catalogHasSession: catalog.some(session => session.sessionId === id), logs })}`);
} finally {
  await server?.close(); clearTimeout(deadline);
}
