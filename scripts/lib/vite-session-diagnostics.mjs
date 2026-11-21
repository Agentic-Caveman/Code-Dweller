import fs from "node:fs/promises";
import { watch } from "node:fs";
import path from "node:path";

// Keep successful read activity in memory; persist it only when native session I/O fails.
export function createViteSessionDiagnostics(dataRoot) {
  const recent = [], active = new Map(), seen = new Set();
  const startedAt = new Date(Date.now() - process.uptime() * 1000).toISOString();
  const logs = path.join(dataRoot, "logs");
  const nativeLog = path.join(logs, "session-persistence-failures.jsonl");
  const identity = value => {
    const absolute = path.resolve(value);
    return process.platform === "win32" ? absolute.toLowerCase() : absolute;
  };
  let nextId = 0;
  async function read(file, request) {
    const id = `${process.pid}-${++nextId}`;
    const entry = { requestId: id, path: file, startedAt: new Date().toISOString(),
      endpoint: request?.url?.split("?")[0], userAgent: String(request?.headers?.["user-agent"] ?? "").slice(0, 240),
      remoteAddress: request?.socket?.remoteAddress };
    active.set(id, entry);
    try { return await fs.readFile(file, "utf8"); }
    catch (error) { entry.error = error.code; throw error; }
    finally {
      active.delete(id); entry.completedAt = new Date().toISOString();
      recent.push(entry); if (recent.length > 64) recent.shift();
    }
  }
  async function collect() {
    const file = await fs.open(nativeLog, "r");
    let text;
    try {
      const { size } = await file.stat();
      const bytes = Buffer.alloc(Math.min(size, 256 * 1024));
      const { bytesRead } = await file.read(bytes, 0, bytes.length, Math.max(0, size - bytes.length));
      text = bytes.subarray(0, bytesRead).toString("utf8");
    } finally { await file.close(); }
    for (const line of text.split("\n")) {
      let event; try { event = JSON.parse(line); } catch { continue; }
      if (!event || event.type !== "sessionPersistenceFailed" || typeof event.attemptId !== "string"
          || typeof event.target !== "string" || typeof event.dataRoot !== "string"
          || identity(event.dataRoot) !== identity(dataRoot) || seen.has(event.attemptId)) continue;
      seen.add(event.attemptId); if (seen.size > 128) seen.delete(seen.values().next().value);
      const matches = entry => identity(entry.path) === identity(event.target);
      const record = { schemaVersion: 1, type: "viteSessionPersistenceCorrelation", attemptId: event.attemptId,
        timestamp: new Date().toISOString(), nativeTimestamp: event.timestamp, nativePid: event.pid,
        pid: process.pid, processStartedAt: startedAt, runtime: process.version, dataRoot,
        target: event.target, activeReads: [...active.values()].filter(matches).slice(-64), recentReads: recent.filter(matches) };
      await fs.appendFile(path.join(logs, "vite-session-persistence-failures.jsonl"), JSON.stringify(record) + "\n");
    }
  }
  async function watchFailures() {
    let watcher, timer;
    try {
      await fs.mkdir(logs, { recursive: true });
      watcher = watch(logs, (_event, name) => {
        if (String(name) !== path.basename(nativeLog)) return;
        clearTimeout(timer);
        timer = setTimeout(() => collect().catch(error => {
          if (error.code !== "ENOENT") console.error("[vite] session failure correlation:", error.message);
        }), 20);
        timer.unref();
      });
      watcher.on("error", error => console.error("[vite] session diagnostic watcher:", error.message));
      watcher.unref();
    } catch (error) { console.error("[vite] session diagnostics unavailable:", error.message); }
    return () => { clearTimeout(timer); watcher?.close(); };
  }
  return { read, watchFailures };
}
