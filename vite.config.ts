import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import type { IncomingMessage, ServerResponse } from "node:http";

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

type DevModelLibraryEntry = {
  id: string;
  name: string;
  path: string;
  sizeBytes: number;
  sizeMb: number;
  lastModified: string;
  quant: string;
  family: string;
  isMmproj: boolean;
  isEmbeddingCandidate: boolean;
  layerCount: number;
  contextLength: number;
  metadataAvailable: boolean;
};

type DevHuggingFaceExplorerResult = {
  id: string;
  name: string;
  family: string;
  provider: string;
  hfRepo: string;
  filename: string;
  description: string;
  quantization: string;
  sizeBytes: number;
  requiredVramGb: number;
  contextWindow: number;
  vision: boolean;
  tools: boolean;
  reasoning: boolean;
  fitsDetectedVram: boolean;
  source: string;
};

type DevModelDownloadProgress = {
  downloadId: string;
  status: string;
  downloadedBytes: number;
  totalBytes: number;
  percent: number;
  modelId?: string | null;
  filePath?: string | null;
  error?: string | null;
  modelName: string;
  filename: string;
};

type DevModelDownloadRequest = {
  downloadId?: string;
  modelName?: string;
  filename?: string;
  sizeBytes?: number | null;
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

function sendJson(response: ServerResponse, statusCode: number, body: unknown) {
  response.statusCode = statusCode;
  response.setHeader("content-type", "application/json; charset=utf-8");
  response.setHeader("cache-control", "no-store");
  response.end(JSON.stringify(body));
}

async function readJsonFile<T>(filePath: string): Promise<T | null> {
  try {
    return JSON.parse(await fs.readFile(filePath, "utf-8")) as T;
  } catch {
    return null;
  }
}

async function readRequestJson<T>(request: IncomingMessage): Promise<T | null> {
  const chunks: Buffer[] = [];
  for await (const chunk of request) {
    chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
  }
  if (chunks.length === 0) return null;
  try {
    return JSON.parse(Buffer.concat(chunks).toString("utf-8")) as T;
  } catch {
    return null;
  }
}

async function collectDevModels(dir: string, modelsRoot: string, entries: DevModelLibraryEntry[]) {
  const dirEntries = await fs.readdir(dir, { withFileTypes: true }).catch(() => []);
  for (const entry of dirEntries) {
    const entryPath = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      await collectDevModels(entryPath, modelsRoot, entries);
      continue;
    }
    if (!entry.isFile() || path.extname(entry.name).toLowerCase() !== ".gguf") continue;
    const metadata = await fs.stat(entryPath);
    const id = path.relative(modelsRoot, entryPath).replace(/\\/g, "/");
    const name = entry.name.replace(/\.gguf$/i, "");
    const lower = id.toLowerCase();
    const isMmproj = lower.includes("mmproj") || lower.includes("mm-proj");
    entries.push({
      id,
      name,
      path: entryPath,
      sizeBytes: metadata.size,
      sizeMb: metadata.size / 1_048_576,
      lastModified: metadata.mtime.toISOString(),
      quant: inferDevQuant(id),
      family: inferDevFamily(id),
      isMmproj,
      isEmbeddingCandidate: !isMmproj,
      layerCount: inferDevLayerCount(id),
      contextLength: inferDevContextLength(id),
      metadataAvailable: false,
    });
  }
}

async function readDevModels() {
  const entries: DevModelLibraryEntry[] = [];
  await collectDevModels(path.join(dataRoot, "models"), path.join(dataRoot, "models"), entries);
  return entries.sort((left, right) => left.id.localeCompare(right.id));
}

function inferDevQuant(id: string) {
  const upper = id.toUpperCase();
  for (const token of upper.split(/[^A-Z0-9_]+/)) {
    if (token.startsWith("Q") || token.startsWith("IQ") || token.includes("MXFP")) return token;
  }
  return "GGUF";
}

function inferDevFamily(id: string) {
  const filename = id.split(/[\\/]/).filter(Boolean).pop() ?? id;
  const stem = filename.replace(/\.gguf$/i, "");
  return stem.split(/[-_.]/).find((part) => part.length > 0) ?? "local";
}

function inferDevLayerCount(id: string) {
  const lower = id.toLowerCase();
  if (lower.includes("120b") || lower.includes("235b") || lower.includes("70b")) return 80;
  if (lower.includes("32b") || lower.includes("30b")) return 64;
  if (lower.includes("14b") || lower.includes("13b")) return 40;
  if (lower.includes("8b") || lower.includes("7b")) return 32;
  return 48;
}

function inferDevContextLength(id: string) {
  const lower = id.toLowerCase();
  if (lower.includes("262k") || lower.includes("262144")) return 262_144;
  if (lower.includes("128k") || lower.includes("128000")) return 128_000;
  return 131_072;
}

function devExplorerFallbackResults(): DevHuggingFaceExplorerResult[] {
  return [
    {
      contextWindow: 131_072,
      description: "Agentic coding model with strong tool-use behavior and long-context repository reasoning.",
      family: "Qwen",
      filename: "qwen3-coder-30b-a3b-instruct-q4_k_m.gguf",
      fitsDetectedVram: true,
      hfRepo: "Qwen/Qwen3-Coder-30B-A3B-Instruct-GGUF",
      id: "qwen-coder-30b-a3b",
      name: "Qwen3 Coder 30B-A3B",
      provider: "Qwen",
      quantization: "Q4_K_M",
      reasoning: true,
      requiredVramGb: 18,
      sizeBytes: 18_000_000_000,
      source: "recommended",
      tools: true,
      vision: true,
    },
    {
      contextWindow: 131_072,
      description: "Balanced local chat model for smaller GPUs and CPU fallback testing.",
      family: "Llama",
      filename: "Meta-Llama-3.1-8B-Instruct-Q4_K_M.gguf",
      fitsDetectedVram: true,
      hfRepo: "bartowski/Meta-Llama-3.1-8B-Instruct-GGUF",
      id: "llama-3.1-8b-instruct",
      name: "Llama 3.1 8B Instruct",
      provider: "Meta",
      quantization: "Q4_K_M",
      reasoning: false,
      requiredVramGb: 6,
      sizeBytes: 4_900_000_000,
      source: "recommended",
      tools: true,
      vision: false,
    },
    {
      contextWindow: 8192,
      description: "Embedding-focused GGUF for local retrieval and smart paste RAG.",
      family: "Nomic",
      filename: "nomic-embed-text-v1.5.Q4_K_M.gguf",
      fitsDetectedVram: true,
      hfRepo: "nomic-ai/nomic-embed-text-v1.5-GGUF",
      id: "nomic-embed-text",
      name: "Nomic Embed Text",
      provider: "Nomic",
      quantization: "Q4_K_M",
      reasoning: false,
      requiredVramGb: 2,
      sizeBytes: 600_000_000,
      source: "recommended",
      tools: false,
      vision: false,
    },
  ];
}

async function readDevExplorerResults(query = "", fitVramOnly = false) {
  const cached = await readJsonFile<{ results?: DevHuggingFaceExplorerResult[] }>(
    path.join(dataRoot, "cache", "model-control-explorer-state.json"),
  );
  const needle = query.trim().toLowerCase();
  return (cached?.results?.length ? cached.results : devExplorerFallbackResults()).filter((result) => {
    if (fitVramOnly && !result.fitsDetectedVram) return false;
    if (!needle) return true;
    return [result.name, result.family, result.provider, result.hfRepo, result.filename, result.description]
      .join(" ")
      .toLowerCase()
      .includes(needle);
  });
}

async function readDevDownloads() {
  const cached = await readJsonFile<DevModelDownloadProgress[]>(path.join(dataRoot, "cache", "model-control-downloads.json"));
  if (cached?.length) return cached;
  const probe = await readJsonFile<{ downloadProgress?: DevModelDownloadProgress }>(
    path.join(dataRoot, "cache", "model-control-verification-state.json"),
  );
  return probe?.downloadProgress ? [probe.downloadProgress] : [];
}

function devSidecarStatus(modelId: string | null | undefined) {
  return {
    loaded: Boolean(modelId),
    modelId: modelId ?? "",
    port: 0,
    contextMax: 0,
    healthReady: Boolean(modelId),
    args: [],
    modelPath: "",
  };
}

async function readDevModelControlState() {
  const models = await readDevModels();
  const probe = await readJsonFile<{ activeModelId?: string | null }>(
    path.join(dataRoot, "cache", "model-control-verification-state.json"),
  );
  return {
    dataRoot,
    models,
    embeddingModels: models.filter((model) => model.isEmbeddingCandidate),
    mmprojModels: models.filter((model) => model.isMmproj),
    hardware: {
      gpus: [
        { index: 0, name: "Browser verification GPU 0", vramTotalMb: 16_384, vramUsedMb: 0, vramFreeMb: 16_384 },
        { index: 1, name: "Browser verification GPU 1", vramTotalMb: 12_288, vramUsedMb: 0, vramFreeMb: 12_288 },
      ],
      totalVramMb: 28_672,
      nvidiaSmiStatus: "browser-dev-fallback",
    },
    inferenceStatus: devSidecarStatus(probe?.activeModelId),
    embeddingStatus: devSidecarStatus(null),
    explorerResults: await readDevExplorerResults(),
    downloads: await readDevDownloads(),
    timestamp: new Date().toISOString(),
  };
}

async function runDevModelDownloadProbe(request: IncomingMessage) {
  const body = await readRequestJson<DevModelDownloadRequest>(request);
  const filename = body?.filename || "model-control-download-probe.gguf";
  const target = path.join(dataRoot, "cache", "model-control-download-probe.gguf");
  await fs.mkdir(path.dirname(target), { recursive: true });
  await fs.writeFile(target, "model control browser download probe\n", "utf-8");
  const size = Buffer.byteLength("model control browser download probe\n");
  const progress: DevModelDownloadProgress = {
    downloadId: body?.downloadId || "browser-t14-download-probe",
    status: "complete",
    downloadedBytes: size,
    totalBytes: size,
    percent: 100,
    modelId: "cache/model-control-download-probe.gguf",
    filePath: target,
    error: null,
    modelName: body?.modelName || "T-14 Browser Download Probe",
    filename,
  };
  await fs.writeFile(path.join(dataRoot, "cache", "model-control-downloads.json"), JSON.stringify([progress], null, 2), "utf-8");
  return progress;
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
      server.middlewares.use("/__codedweller/model-control-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "model-control-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "model control verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/hf-explorer-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "hf-explorer-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "HuggingFace explorer verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/permission-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "permission-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "permission verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/autonomous-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "autonomous-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "autonomous verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/tooling-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "tooling-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "tooling verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/model-control-state", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevModelControlState());
        } catch {
          sendJson(response, 404, { error: "model control state unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/model-control-hf-search", async (request, response) => {
        try {
          const requestUrl = new URL(request.url ?? "", "http://localhost");
          const query = requestUrl.searchParams.get("query") ?? "";
          const fitVramOnly = requestUrl.searchParams.get("fitVramOnly") === "true";
          sendJson(response, 200, await readDevExplorerResults(query, fitVramOnly));
        } catch {
          sendJson(response, 404, { error: "model control explorer unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/model-control-hf-download", async (request, response) => {
        try {
          sendJson(response, 200, await runDevModelDownloadProbe(request));
        } catch {
          sendJson(response, 404, { error: "model control download unavailable" });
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
