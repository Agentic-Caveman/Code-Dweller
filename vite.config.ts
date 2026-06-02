import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";

const host = process.env.TAURI_DEV_HOST;
const dataRoot = process.env.CODE_DWELLER_APP_DATA_ROOT || path.join(os.homedir(), ".codedweller");

type DevSessionData = {
  sessionId: string;
  createdAt: string;
  updatedAt: string;
  messages?: Array<{ content?: string }>;
  tokenCount?: number;
  contextSize?: number;
  title?: string;
};

function isSafeSessionId(sessionId: string) {
  return /^sess-[A-Za-z0-9_-]{1,115}$/.test(sessionId);
}

function sessionPreview(session: DevSessionData) {
  const message = [...(session.messages ?? [])]
    .reverse()
    .find((candidate) => String(candidate.content ?? "").trim());
  return String(message?.content ?? "No messages yet").trim().slice(0, 120);
}

async function readDevSession(sessionId: string): Promise<DevSessionData | null> {
  if (!isSafeSessionId(sessionId)) return null;
  const sessionPath = path.join(dataRoot, "sessions", `${sessionId}.json`);
  try {
    return JSON.parse(await fs.readFile(sessionPath, "utf-8")) as DevSessionData;
  } catch {
    return null;
  }
}

async function readDevSessionList() {
  const sessionsDir = path.join(dataRoot, "sessions");
  const entries = await fs.readdir(sessionsDir, { withFileTypes: true }).catch(() => []);
  const sessions = await Promise.all(
    entries
      .filter((entry) => entry.isFile() && entry.name.endsWith(".json"))
      .map(async (entry) => {
        const sessionId = entry.name.replace(/\.json$/, "");
        const session = await readDevSession(sessionId);
        if (!session) return null;
        return {
          sessionId: session.sessionId,
          createdAt: session.createdAt,
          updatedAt: session.updatedAt,
          messageCount: session.messages?.length ?? 0,
          preview: sessionPreview(session),
          title: session.title || "New session",
          tokenCount: session.tokenCount ?? 0,
          contextSize: session.contextSize ?? 0,
        };
      }),
  );
  return sessions
    .filter((session) => session !== null)
    .sort((left, right) => String(right.updatedAt).localeCompare(String(left.updatedAt)));
}

function codeDwellerVerificationPlugin() {
  return {
    name: "code-dweller-verification-state",
    configureServer(server) {
      server.middlewares.use("/__codedweller/verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/execution-stream-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "execution-stream-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "execution stream verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/panel-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "panel-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "panel verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/error-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "error-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "error verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/snapshot-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "snapshot-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "snapshot verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/sidecar-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "sidecar-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "sidecar verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/inference-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "inference-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "inference verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/model-profile-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "model-profile-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "model profile verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/chat-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "chat-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "chat verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/chat-completion-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "chat-completion-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "chat completion verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/token-counter-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "token-counter-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "token counter verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/session-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "session-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "session verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/incognito-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "incognito-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "incognito verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/slash-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "slash-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "slash verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/smart-paste-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "smart-paste-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "smart paste verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/smart-paste-rag-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "smart-paste-rag-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "smart paste rag verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/task-board-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "task-board-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "task board verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/task-board-patch-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "task-board-patch-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "task board patch verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/compact-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "compact-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "compact verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/compact-redesign-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "compact-redesign-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "compact redesign verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/session-list", async (_request, response) => {
        try {
          const sessions = await readDevSessionList();
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(JSON.stringify(sessions));
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "session list unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/session/", async (request, response) => {
        const sessionId = decodeURIComponent((request.url ?? "").replace(/^\/+/, ""));
        const session = await readDevSession(sessionId);
        if (!session) {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "session unavailable" }));
          return;
        }
        response.statusCode = 200;
        response.setHeader("content-type", "application/json; charset=utf-8");
        response.setHeader("cache-control", "no-store");
        response.end(JSON.stringify(session));
      });
    },
  };
}

// https://vite.dev/config/
export default defineConfig(async () => ({
  plugins: [react(), tailwindcss(), codeDwellerVerificationPlugin()],

  // Vite options tailored for Tauri development and only applied in `tauri dev` or `tauri build`
  //
  // 1. prevent Vite from obscuring rust errors
  clearScreen: false,
  // 2. tauri expects a fixed port, fail if that port is not available
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      // 3. tell Vite to ignore watching `src-tauri`
      ignored: ["**/src-tauri/**"],
    },
  },
}));
