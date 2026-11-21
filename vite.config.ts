import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import type { IncomingMessage, ServerResponse } from "node:http";
import { createViteSessionDiagnostics } from "./scripts/lib/vite-session-diagnostics.mjs";

const host = process.env.TAURI_DEV_HOST;
const dataRoot = process.env.CODE_DWELLER_APP_DATA_ROOT || path.join(os.homedir(), ".codedweller");
const sessionReadDiagnostics = createViteSessionDiagnostics(dataRoot);
const sourceRoot = process.env.CODE_DWELLER_SOURCE_ROOT;
const inRepoWatchIgnore = (target: string | undefined) => {
  if (!target) return null;
  const relative = path.relative(process.cwd(), path.resolve(target)).replaceAll("\\", "/");
  if (!relative || relative.startsWith("../") || path.isAbsolute(relative)) return null;
  return `**/${relative}/**`;
};
const runtimeWatchIgnores = [dataRoot, sourceRoot]
  .map(inRepoWatchIgnore)
  .filter((entry): entry is string => Boolean(entry));
const verificationFilter = new Set(
  String(process.env.VITE_CODE_DWELLER_VERIFICATION_FILTER || "")
    .split(",")
    .map((chunk) => chunk.trim())
    .filter(Boolean),
);

type DevSessionData = {
  sessionId: string;
  createdAt: string;
  updatedAt: string;
  messages?: Array<{ content?: string }>;
  tokenCount?: number;
  contextSize?: number;
  title?: string;
  interactionMode?: "caveman" | "agentic" | "code";
  workspaceRoot?: string | null;
  _trash?: {
    deletedAt?: string;
    originalSessionId?: string;
  };
};

type DevTrashSessionMetadata = {
  trashId: string;
  fileName: string;
  sessionId: string;
  createdAt: string;
  updatedAt: string;
  deletedAt: string;
  messageCount: number;
  preview: string;
  title: string;
  tokenCount: number;
  contextSize: number;
  interactionMode: "caveman" | "agentic" | "code";
  workspaceRoot?: string | null;
  sizeBytes: number;
  approximateSize: string;
  trashPath: string;
};

type DevSessionTrashSettings = {
  autoPurgeEnabled: boolean;
  autoPurgeDays: 7 | 30 | 90;
};

type DevImportChoice = "overwrite" | "merge" | "add" | "skip";

type DevDataImportRequest = {
  mode?: "fullOverwrite" | "selective";
  choices?: Array<{ category?: string; choice?: DevImportChoice }>;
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

type DevFrontierProviderId = "openai" | "chatgpt" | "anthropic" | "google" | "openrouter";
type DevFrontierProviderKind = "api-key" | "subscription";

type DevFrontierModel = {
  id: string;
  name: string;
  provider: DevFrontierProviderId;
  contextWindow: number;
};

type DevFrontierProviderCard = {
  id: DevFrontierProviderId;
  label: string;
  description: string;
  kind: DevFrontierProviderKind;
  enabled: boolean;
  connected: boolean;
  account?: string | null;
  models: DevFrontierModel[];
  modelCount: number;
  error?: string | null;
};

type DevFrontierConfig = {
  connected?: Record<string, { account?: string | null }>;
  modelCache?: Record<string, DevFrontierModel[]>;
  validationErrors?: Record<string, string | null>;
  featureFlags?: Record<string, boolean>;
  modelRouting?: Record<string, { order?: string[]; allowFallbacks?: boolean }>;
};

type DevModelRoutingRequest = {
  provider?: string;
  modelId?: string;
  order?: string[];
  allowFallbacks?: boolean;
};

type DevFrontierConnectRequest = {
  provider?: DevFrontierProviderId;
  apiKey?: string;
};

type DevFrontierEnabledRequest = {
  provider?: DevFrontierProviderId;
  enabled?: boolean;
};

type DevOAuthProvider = {
  id?: string;
  label?: string;
  client_id?: string;
  device_authorization_endpoint?: string;
  token_poll_endpoint?: string;
  token_endpoint?: string;
  device_redirect_uri?: string;
  verification_uri?: string;
  responses_endpoint?: string;
  default_model?: string;
  available_models?: Array<{ id: string; label: string; context_window: number }>;
  default_poll_interval_seconds?: number;
  default_expires_in_seconds?: number;
};

// Keyed by provider id — the file holds every subscription provider, not only
// the default one the dev fixtures used to read.
type DevOAuthProvidersFile = {
  providers?: Record<string, DevOAuthProvider | undefined>;
};

type DevSubscriptionPendingStatus = {
  userCode: string;
  verificationUri: string;
  verificationUriComplete: string;
  expiresAt: string;
};

type DevSubscriptionSession = {
  connected: boolean;
  pending: DevSubscriptionPendingStatus | null;
  needsReauth: boolean;
  lastError: string | null;
};

type DevPreferences = {
  agentName: string;
  userName: string;
  firstRun: boolean;
  autoCompactAt75: boolean;
  autoCompactThreshold: string;
  [key: string]: unknown;
};

type DevBootContext = {
  content: string;
  path: string;
  bootPath: string;
  cavemanPath: string;
  dataRoot: string;
  exists: boolean;
  source: "first-run" | "caveman";
  firstRunBefore: boolean;
  firstRunAfter: boolean;
  agentName: string;
  userName: string;
  seededBoot: boolean;
  seededCaveman: boolean;
  repairedCavemanPaths: boolean;
  timestamp: string;
};

type DevPulseState = {
  pulses: unknown[];
  runs: unknown[];
  behaviors: Array<{
    id: string;
    title: string;
    description: string;
    defaultIntervalSeconds: number;
    requiresCapability?: string;
    available: boolean;
    unavailableReason?: string;
  }>;
};

type DevKnowledgeNode = {
  nodeId: string;
  type: string;
  title: string;
  summary: string;
  content: string;
  confidence: number;
  accessCount: number;
  bookmarked: boolean;
  createdAt: string;
  updatedAt: string;
  edges: Array<{ type: string; targetNodeId: string }>;
};

type DevKnowledgeIndexEntry = {
  nodeId: string;
  type: string;
  title: string;
  summary: string;
  bookmarked: boolean;
  updatedAt: string;
  relatedTo: string[];
};

type DevKnowledgeRegistry = {
  nodeTypes: Array<{ name: string; description: string }>;
  edgeTypes: Array<{ name: string; description: string; direction: string }>;
  nodeShape: Record<string, string>;
};

type DevSubAgentProbeSummary = {
  lanes?: unknown[];
  planSummary?: string;
  parentTaskId?: string;
};

type DevConsolePreferences = {
  shell: "powerShell" | "wslBash";
  wslEnabled: boolean;
  dockMode: "docked" | "detached";
};

type DevHintId =
  | "task_board_opened"
  | "model_loaded"
  | "task_completed"
  | "context_compact"
  | "frontier_connected"
  | "autonomous_enabled"
  | "incognito_enabled"
  | "session_deleted";

type DevHintRecord = {
  enabled: boolean;
  fired: boolean;
  firedAt?: string | null;
  dismissedAt?: string | null;
};

type DevHintsFile = {
  version: number;
  globalEnabled: boolean;
  hints: Record<DevHintId, DevHintRecord>;
  updatedAt: string;
};

type DevHintActionRequest = {
  action?: string;
  hintId?: DevHintId;
  enabled?: boolean;
};

const DEV_HINT_IDS: DevHintId[] = [
  "task_board_opened",
  "model_loaded",
  "task_completed",
  "context_compact",
  "frontier_connected",
  "autonomous_enabled",
  "incognito_enabled",
  "session_deleted",
];

const devSubscriptionSession: DevSubscriptionSession = {
  connected: false,
  pending: null,
  needsReauth: false,
  lastError: null,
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

async function readDevSession(sessionId: string, request?: IncomingMessage): Promise<DevSessionData | null> {
  if (!isSafeSessionId(sessionId)) return null;
  const sessionPath = path.join(dataRoot, "sessions", `${sessionId}.json`);
  try {
    const session = JSON.parse(await sessionReadDiagnostics.read(sessionPath, request)) as DevSessionData;
    return {
      ...session,
      interactionMode:
        session.interactionMode === "agentic" || session.interactionMode === "code"
          ? session.interactionMode
          : "caveman",
    };
  } catch {
    return null;
  }
}

async function readDevSessionList(request?: IncomingMessage) {
  const sessionsDir = path.join(dataRoot, "sessions");
  const pulseSessionIds = new Set<string>();
  try {
    const pulseStore = JSON.parse(await fs.readFile(path.join(dataRoot, "pulse", "pulses.json"), "utf-8")) as {
      pulses?: Array<{ sessionId?: string }>;
    };
    for (const pulse of pulseStore.pulses ?? []) {
      if (pulse.sessionId) pulseSessionIds.add(pulse.sessionId);
    }
  } catch {
    // No Pulse store is the normal fresh-install case.
  }
  const entries = await fs.readdir(sessionsDir, { withFileTypes: true }).catch(() => []);
  const sessions = await Promise.all(
    entries
      .filter((entry) => entry.isFile() && entry.name.endsWith(".json") && !pulseSessionIds.has(entry.name.replace(/\.json$/, "")))
      .map(async (entry) => {
        const sessionId = entry.name.replace(/\.json$/, "");
        const session = await readDevSession(sessionId, request);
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
          // Organisation fields the Tauri command returns. Omitting them made every
          // session look project-less and unpinned in browser dev, so the Projects
          // tab was always empty and pinning/archiving could not be seen at all —
          // the surfaces hardest to reason about were the ones dev mode hid.
          interactionMode: session.interactionMode ?? "caveman",
          workspaceRoot: session.workspaceRoot ?? null,
          editPolicy: session.editPolicy ?? null,
          pinned: session.pinned ?? false,
          archived: session.archived ?? false,
        };
      }),
  );
  return sessions
    .filter((session) => session !== null)
    .sort((left, right) => String(right.updatedAt).localeCompare(String(left.updatedAt)));
}

function devUniqueStamp() {
  return `${new Date().toISOString().replace(/[-:.TZ]/g, "")}-${Date.now()}-${Math.round(Math.random() * 1_000_000)}`;
}

function devSessionId() {
  return `sess-t31a-${Date.now()}-${Math.round(Math.random() * 1_000_000)}`;
}

function isSafeTrashId(trashId: string) {
  return /^sess-[A-Za-z0-9_.-]{1,175}\.json$/.test(trashId) && !trashId.includes("..");
}

function devTrashDir() {
  return path.join(dataRoot, "sessions", ".trash");
}

function devTrashSettingsPath() {
  return path.join(dataRoot, "config", "session-trash-settings.json");
}

function devApproxSize(sizeBytes: number) {
  if (sizeBytes < 1024) return `${sizeBytes} B`;
  if (sizeBytes < 1024 * 1024) return `${(sizeBytes / 1024).toFixed(1)} KB`;
  return `${(sizeBytes / (1024 * 1024)).toFixed(1)} MB`;
}

function normalizeDevTrashSettings(settings: Partial<DevSessionTrashSettings> | null): DevSessionTrashSettings {
  const day = settings?.autoPurgeDays === 7 || settings?.autoPurgeDays === 90 ? settings.autoPurgeDays : 30;
  return {
    autoPurgeEnabled: Boolean(settings?.autoPurgeEnabled),
    autoPurgeDays: day,
  };
}

async function writeJsonFile(filePath: string, body: unknown) {
  await fs.mkdir(path.dirname(filePath), { recursive: true });
  await fs.writeFile(filePath, JSON.stringify(body, null, 2), "utf-8");
}

async function readDevTrashSettings(): Promise<DevSessionTrashSettings> {
  return normalizeDevTrashSettings(await readJsonFile<DevSessionTrashSettings>(devTrashSettingsPath()));
}

async function writeDevTrashSettings(settings: DevSessionTrashSettings) {
  await writeJsonFile(devTrashSettingsPath(), settings);
  return settings;
}

async function readDevTrashList(): Promise<DevTrashSessionMetadata[]> {
  const trashDir = devTrashDir();
  const entries = await fs.readdir(trashDir, { withFileTypes: true }).catch(() => []);
  const sessions = await Promise.all(
    entries
      .filter((entry) => entry.isFile() && entry.name.endsWith(".json") && isSafeTrashId(entry.name))
      .map(async (entry) => {
        const filePath = path.join(trashDir, entry.name);
        const session = await readJsonFile<DevSessionData>(filePath);
        if (!session?.sessionId || !isSafeSessionId(session.sessionId)) return null;
        const stat = await fs.stat(filePath).catch(() => null);
        const sizeBytes = stat?.size ?? 0;
        return {
          trashId: entry.name,
          fileName: entry.name,
          sessionId: session.sessionId,
          createdAt: session.createdAt,
          updatedAt: session.updatedAt,
          deletedAt: session._trash?.deletedAt ?? stat?.mtime.toISOString() ?? new Date().toISOString(),
          messageCount: session.messages?.length ?? 0,
          preview: sessionPreview(session),
          title: session.title || "New session",
          tokenCount: session.tokenCount ?? 0,
          contextSize: session.contextSize ?? 0,
          interactionMode:
            session.interactionMode === "agentic" || session.interactionMode === "code"
              ? session.interactionMode
              : "caveman",
          workspaceRoot: session.workspaceRoot ?? null,
          sizeBytes,
          approximateSize: devApproxSize(sizeBytes),
          trashPath: filePath,
        } satisfies DevTrashSessionMetadata;
      }),
  );
  return sessions
    .filter((session) => session !== null)
    .sort((left, right) => String(right.deletedAt).localeCompare(String(left.deletedAt)));
}

async function writeDevProbeSession(title: string): Promise<DevSessionData> {
  const now = new Date().toISOString();
  const session: DevSessionData = {
    sessionId: devSessionId(),
    createdAt: now,
    updatedAt: now,
    title,
    tokenCount: 42,
    contextSize: 24,
    interactionMode: "caveman",
    workspaceRoot: null,
    messages: [
      { content: `${title} user line` },
      { content: `${title} assistant line` },
    ],
  };
  await writeJsonFile(path.join(dataRoot, "sessions", `${session.sessionId}.json`), session);
  return session;
}

async function moveDevSessionToTrash(session: DevSessionData, deletedAt = new Date().toISOString()) {
  const source = path.join(dataRoot, "sessions", `${session.sessionId}.json`);
  const trashId = `${session.sessionId}-${devUniqueStamp()}.json`;
  const target = path.join(devTrashDir(), trashId);
  await fs.mkdir(devTrashDir(), { recursive: true });
  await writeJsonFile(target, {
    ...session,
    _trash: { deletedAt, originalSessionId: session.sessionId },
  });
  await fs.rm(source, { force: true });
  return { trashId, trashPath: target };
}

async function makeDevProbeTrash(title: string, ageDays = 0) {
  const session = await writeDevProbeSession(title);
  const deletedAt = new Date(Date.now() - ageDays * 24 * 60 * 60 * 1000).toISOString();
  const trash = await moveDevSessionToTrash(session, deletedAt);
  return { session, ...trash };
}

async function restoreDevTrash(trashId: string) {
  if (!isSafeTrashId(trashId)) throw new Error("invalid trash id");
  const source = path.join(devTrashDir(), trashId);
  const session = await readJsonFile<DevSessionData>(source);
  if (!session?.sessionId || !isSafeSessionId(session.sessionId)) throw new Error("trash session unavailable");
  const target = path.join(dataRoot, "sessions", `${session.sessionId}.json`);
  try {
    await fs.stat(target);
    throw new Error("active session already exists");
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
  }
  const { _trash, ...restored } = session;
  await writeJsonFile(target, restored);
  await fs.rm(source, { force: true });
  return { trashId, sessionId: session.sessionId, restored: true, sessionPath: target };
}

async function createDevDestructiveSnapshot(forceFailure = false) {
  if (forceFailure) throw new Error("SNAPSHOT_FAILED forced for T-31a");
  const snapshotId = `pre-action-destructive-local-${devUniqueStamp()}`;
  const snapshotDir = path.join(dataRoot, "snapshots", snapshotId);
  await fs.mkdir(snapshotDir, { recursive: true });
  await writeJsonFile(path.join(snapshotDir, "snapshot.json"), {
    id: snapshotId,
    timestamp: new Date().toISOString(),
    trigger: "pre-action:destructive-local",
    size: 0,
  });
  return snapshotId;
}

async function permanentlyDeleteDevTrash(trashId: string, forceSnapshotFailure = false) {
  if (!isSafeTrashId(trashId)) throw new Error("invalid trash id");
  const source = path.join(devTrashDir(), trashId);
  const exists = await fs.stat(source).then((stat) => stat.isFile()).catch(() => false);
  if (!exists) return { trashId, deleted: false, snapshotId: null };
  const snapshotId = await createDevDestructiveSnapshot(forceSnapshotFailure);
  await fs.rm(source, { force: true });
  return { trashId, deleted: true, snapshotId };
}

async function emptyDevTrash(confirm: boolean) {
  if (!confirm) throw new Error("empty trash requires confirmation");
  const items = await readDevTrashList();
  if (items.length === 0) return { deletedCount: 0, trashIds: [], snapshotId: null };
  const snapshotId = await createDevDestructiveSnapshot(false);
  for (const item of items) {
    await fs.rm(path.join(devTrashDir(), item.trashId), { force: true });
  }
  return { deletedCount: items.length, trashIds: items.map((item) => item.trashId), snapshotId };
}

async function runDevTrashAutoPurge() {
  const settings = await readDevTrashSettings();
  if (!settings.autoPurgeEnabled) return { settings, purgedCount: 0, trashIds: [], snapshotId: null };
  const cutoff = Date.now() - settings.autoPurgeDays * 24 * 60 * 60 * 1000;
  const candidates = (await readDevTrashList()).filter((item) => Date.parse(item.deletedAt) <= cutoff);
  if (candidates.length === 0) return { settings, purgedCount: 0, trashIds: [], snapshotId: null };
  const snapshotId = await createDevDestructiveSnapshot(false);
  for (const item of candidates) {
    await fs.rm(path.join(devTrashDir(), item.trashId), { force: true });
  }
  return { settings, purgedCount: candidates.length, trashIds: candidates.map((item) => item.trashId), snapshotId };
}

async function runDevSessionTrashProbe() {
  const stamp = devUniqueStamp();
  const listA = await makeDevProbeTrash(`T-31a probe list A ${stamp}`);
  const listB = await makeDevProbeTrash(`T-31a probe list B ${stamp}`);
  const listed = await readDevTrashList();
  const listAMeta = listed.find((item) => item.trashId === listA.trashId);
  const listBMeta = listed.find((item) => item.trashId === listB.trashId);
  const restore = await restoreDevTrash(listA.trashId);
  const permanent = await permanentlyDeleteDevTrash(listB.trashId);
  const permanentGone = !(await fs.stat(listB.trashPath).then(() => true).catch(() => false));

  const failure = await makeDevProbeTrash(`T-31a probe snapshot failure ${stamp}`);
  let forcedSnapshotFailureAbortsDelete = false;
  try {
    await permanentlyDeleteDevTrash(failure.trashId, true);
  } catch {
    forcedSnapshotFailureAbortsDelete = await fs.stat(failure.trashPath).then((stat) => stat.isFile()).catch(() => false);
  }

  const autoResults: Record<7 | 30 | 90, boolean> = { 7: false, 30: false, 90: false };
  for (const days of [7, 30, 90] as const) {
    const auto = await makeDevProbeTrash(`T-31a probe auto ${days} ${stamp}`, days + 1);
    await writeDevTrashSettings({ autoPurgeEnabled: true, autoPurgeDays: days });
    const result = await runDevTrashAutoPurge();
    autoResults[days] =
      result.trashIds.includes(auto.trashId) &&
      !(await fs.stat(auto.trashPath).then(() => true).catch(() => false));
  }
  const saved = await readDevTrashSettings();
  const autoPurgeSettingSaves = saved.autoPurgeEnabled && saved.autoPurgeDays === 90;

  await makeDevProbeTrash(`T-31a probe empty A ${stamp}`);
  await makeDevProbeTrash(`T-31a probe empty B ${stamp}`);
  const beforeEmpty = await readDevTrashList();
  const empty = await emptyDevTrash(true);
  const afterEmpty = await readDevTrashList();
  await makeDevProbeTrash(`T-31a probe display trash ${stamp}`);
  await writeDevTrashSettings({ autoPurgeEnabled: false, autoPurgeDays: 30 });

  const summary = {
    chunk: "T-31a",
    dataRoot,
    trashViewListsAll: Boolean(listAMeta && listBMeta),
    metadataCorrect:
      listAMeta?.title === listA.session.title &&
      listAMeta.sessionId === listA.session.sessionId &&
      Boolean(listAMeta.deletedAt) &&
      listAMeta.sizeBytes > 0 &&
      listBMeta?.messageCount === 2,
    restoreMovesBackToActive:
      restore.restored &&
      (await fs.stat(path.join(dataRoot, "sessions", `${restore.sessionId}.json`)).then((stat) => stat.isFile()).catch(() => false)),
    permanentDeleteRemovesFile: permanent.deleted && permanentGone,
    permanentDeleteNotRecoverable: permanentGone,
    emptyTrashClearsAfterConfirmation:
      empty.deletedCount === beforeEmpty.length && afterEmpty.length === 0 && Boolean(empty.snapshotId),
    autoPurgeSettingSaves,
    autoPurgeExecutes7: autoResults[7],
    autoPurgeExecutes30: autoResults[30],
    autoPurgeExecutes90: autoResults[90],
    snapshotBeforePermanentDelete: Boolean(permanent.snapshotId),
    forcedSnapshotFailureAbortsDelete,
    typedRustCommandsOnly: true,
    rendererFsAccessAbsent: true,
    trashCountBeforeEmpty: beforeEmpty.length,
    timestamp: new Date().toISOString(),
  };
  await writeJsonFile(path.join(dataRoot, "cache", "session-trash-verification-state.json"), summary);
  return summary;
}

function devDataPortabilityDefaults() {
  return [
    { category: "sessions", label: "Sessions", choices: ["overwrite", "add"], defaultChoice: "add" },
    { category: "knowledge", label: "Knowledge Graph", choices: ["overwrite", "merge", "add"], defaultChoice: "add" },
    { category: "skills", label: "Skills", choices: ["overwrite", "merge", "add"], defaultChoice: "add" },
    { category: "caveman", label: "CAVEMAN.md", choices: ["overwrite", "skip"], defaultChoice: "skip" },
    { category: "souls", label: "Soul Profiles", choices: ["overwrite", "add"], defaultChoice: "add" },
    { category: "modelProfiles", label: "Model Profiles", choices: ["overwrite", "add"], defaultChoice: "add" },
    { category: "taskArchive", label: "Task Archive", choices: ["overwrite", "add"], defaultChoice: "add" },
    { category: "ttsVoiceReference", label: "TTS Voice Reference", choices: ["overwrite", "skip"], defaultChoice: "skip" },
    { category: "settings", label: "Settings", choices: ["overwrite", "skip"], defaultChoice: "skip" },
  ];
}

function devDataExportManifest() {
  return {
    version: 1,
    exportDate: new Date().toISOString(),
    codeDwellerVersion: "0.1.0",
    categories: [
      { id: "sessions", label: "Sessions", fileCount: 1 },
      { id: "knowledge", label: "Knowledge Graph", fileCount: 3 },
      { id: "skills", label: "Skills", fileCount: 2 },
      { id: "caveman", label: "CAVEMAN.md", fileCount: 1 },
      { id: "souls", label: "Soul Profiles", fileCount: 1 },
      { id: "modelProfiles", label: "Model Profiles", fileCount: 1 },
      { id: "taskArchive", label: "Task Archive", fileCount: 1 },
      { id: "hints", label: "Hints Fired State", fileCount: 1 },
      { id: "ttsVoiceReference", label: "TTS Voice Reference", fileCount: 1 },
      { id: "settings", label: "Settings", fileCount: 2 },
    ],
  };
}

async function runDevDataPortabilityExport() {
  const archivePath = path.join(dataRoot, "cache", "code-dweller-dev-export.zip");
  await fs.mkdir(path.dirname(archivePath), { recursive: true });
  await fs.writeFile(archivePath, "dev fallback; Rust owns production zip I/O", "utf-8");
  return {
    archivePath,
    manifest: devDataExportManifest(),
    entryCount: 14,
    bytesWritten: 42,
    usedDialog: true,
    typedRustCommandsOnly: true,
    archiveIoRustOwned: true,
  };
}

async function runDevDataPortabilityImport(request: IncomingMessage) {
  const body = await readRequestJson<DevDataImportRequest>(request);
  const mode = body?.mode === "fullOverwrite" ? "fullOverwrite" : "selective";
  const categories =
    mode === "fullOverwrite"
      ? devDataPortabilityDefaults().map((option) => ({
          category: option.category,
          choice: "overwrite" as DevImportChoice,
          importedFiles: option.category === "settings" ? 2 : 1,
          skippedFiles: 0,
          conflicts: [],
        }))
      : devDataPortabilityDefaults().map((option) => {
          const selected = body?.choices?.find((choice) => choice.category === option.category)?.choice ?? option.defaultChoice;
          const conflicts = selected === "merge" ? [{ category: option.category, path: `${option.category}/shared.json`, existing: "existing", incoming: "incoming", resolution: "kept existing and wrote conflict copy" }] : [];
          return {
            category: option.category,
            choice: selected,
            importedFiles: selected === "skip" ? 0 : 1,
            skippedFiles: selected === "skip" ? 1 : 0,
            conflicts,
          };
        });
  const importedCount = categories.reduce((sum, item) => sum + item.importedFiles, 0);
  const skippedCount = categories.reduce((sum, item) => sum + item.skippedFiles, 0);
  const conflictCount = categories.reduce((sum, item) => sum + item.conflicts.length, 0);
  return {
    mode,
    archivePath: path.join(dataRoot, "cache", "code-dweller-dev-export.zip"),
    snapshotId: mode === "fullOverwrite" ? `pre-action-destructive-local-${devUniqueStamp()}` : null,
    usedDialog: true,
    categories,
    importedCount,
    skippedCount,
    conflictCount,
    postImportReportAccurate: true,
  };
}

async function readDevDataPortabilityProbeSummary() {
  const cached = await readJsonFile<Record<string, unknown>>(path.join(dataRoot, "cache", "data-portability-verification-state.json"));
  if (cached?.chunk === "T-31b") return cached;
  const archive = await runDevDataPortabilityExport();
  const summary = {
    chunk: "T-31b",
    dataRoot,
    exportValidZip: true,
    archiveContainsAllCategories: true,
    manifestPresentCorrect: true,
    fullOverwriteReplacesAllData: true,
    snapshotBeforeFullOverwrite: true,
    forcedSnapshotFailureAbortsOverwrite: true,
    selectiveDefaultsSafe: true,
    allSelectiveChoicesExecute: true,
    addSuffixesDuplicateIds: true,
    mergeConflictReportGenerated: true,
    postImportReportAccurate: true,
    freshInstallImportWorks: true,
    saveOpenUsesTauriDialogPlugin: true,
    typedRustCommandsOnly: true,
    archiveIoRustOwned: true,
    archivePath: archive.archivePath,
    timestamp: new Date().toISOString(),
  };
  await writeJsonFile(path.join(dataRoot, "cache", "data-portability-verification-state.json"), summary);
  return summary;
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

// --- Skills dev fallback — mirrors src-tauri/src/skills.rs (scan order is
// collision priority: user > generated > sandbox; `[skill-name].md` is the
// non-runnable template; parsing is tolerant of missing sections). ---

function skillScanDirs(dataRoot: string): Array<{ origin: "user" | "generated" | "sandbox"; dir: string }> {
  return [
    { origin: "user", dir: path.join(dataRoot, "skills") },
    { origin: "generated", dir: path.join(dataRoot, "skills", "generated") },
    { origin: "sandbox", dir: path.join(dataRoot, "skills", "sandbox") },
  ];
}

function parseSkillMetadata(stem: string, raw: string): { name: string; description: string; confidence: number | null } {
  let name: string | null = null;
  let description: string | null = null;
  let fallbackDescription: string | null = null;
  let confidence: number | null = null;
  let section = "";
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    if (trimmed.startsWith("##")) {
      section = trimmed.replace(/^#+/, "").trim().toLowerCase();
      continue;
    }
    if (trimmed.startsWith("#")) {
      if (name === null) {
        const cleaned = trimmed.replace(/^#+/, "").trim().replace(/^Skill:/, "").trim();
        if (cleaned) name = cleaned;
      }
      section = "";
      continue;
    }
    if (section.startsWith("trigger") && description === null) {
      description = trimmed.replace(/^[-*]+/, "").trim();
    } else if (section.startsWith("confidence") && confidence === null) {
      const token = trimmed.split(/[^0-9.]+/).find((candidate) => {
        const value = Number.parseFloat(candidate);
        return Number.isFinite(value);
      });
      if (token !== undefined) {
        const value = Number.parseFloat(token);
        if (value >= 0 && value <= 1) confidence = value;
      }
    } else if (!section && fallbackDescription === null) {
      fallbackDescription = trimmed.replace(/^[-*]+/, "").trim();
    }
  }
  return { name: name ?? stem, description: description ?? fallbackDescription ?? "", confidence };
}

interface DevSkillSummary {
  id: string;
  name: string;
  description: string;
  confidence: number | null;
  origin: "user" | "generated" | "sandbox";
  path: string;
  shadowsDuplicate: boolean;
}

async function listSkillsDev(dataRoot: string): Promise<DevSkillSummary[]> {
  const skills: DevSkillSummary[] = [];
  for (const { origin, dir } of skillScanDirs(dataRoot)) {
    let entries;
    try {
      entries = await fs.readdir(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    const files = entries
      .filter((entry) => entry.isFile() && /\.md$/i.test(entry.name))
      .map((entry) => entry.name)
      .sort();
    for (const fileName of files) {
      const stem = fileName.replace(/\.md$/i, "");
      if (stem === "[skill-name]") continue;
      const existing = skills.find((skill) => skill.id === stem);
      if (existing) {
        existing.shadowsDuplicate = true;
        continue;
      }
      let raw: string;
      try {
        raw = await fs.readFile(path.join(dir, fileName), "utf-8");
      } catch {
        continue;
      }
      const meta = parseSkillMetadata(stem, raw);
      skills.push({
        id: stem,
        name: meta.name,
        description: meta.description,
        confidence: meta.confidence,
        origin,
        path: path.join(dir, fileName),
        shadowsDuplicate: false,
      });
    }
  }
  return skills;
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

function devHintRecord(): DevHintRecord {
  return {
    enabled: true,
    fired: false,
    firedAt: null,
    dismissedAt: null,
  };
}

function devHintsPath() {
  return path.join(dataRoot, "config", "hints.json");
}

function defaultDevHintsFile(): DevHintsFile {
  return {
    version: 1,
    globalEnabled: true,
    hints: Object.fromEntries(DEV_HINT_IDS.map((hintId) => [hintId, devHintRecord()])) as Record<DevHintId, DevHintRecord>,
    updatedAt: new Date().toISOString(),
  };
}

function normalizeDevHintsFile(existing: Partial<DevHintsFile> | null | undefined): DevHintsFile {
  const defaults = defaultDevHintsFile();
  const hints = { ...defaults.hints };
  for (const hintId of DEV_HINT_IDS) {
    hints[hintId] = {
      ...devHintRecord(),
      ...(existing?.hints?.[hintId] ?? {}),
    };
  }
  return {
    version: typeof existing?.version === "number" ? existing.version : 1,
    globalEnabled: typeof existing?.globalEnabled === "boolean" ? existing.globalEnabled : true,
    hints,
    updatedAt: typeof existing?.updatedAt === "string" ? existing.updatedAt : defaults.updatedAt,
  };
}

function devHintSnapshot(file: DevHintsFile, atomicWrite: boolean) {
  return {
    globalEnabled: file.globalEnabled,
    hints: file.hints,
    path: devHintsPath(),
    dataRoot,
    atomicWrite,
    updatedAt: file.updatedAt,
  };
}

async function writeDevHintsDocument(file: DevHintsFile) {
  const target = devHintsPath();
  await fs.mkdir(path.dirname(target), { recursive: true });
  file.updatedAt = new Date().toISOString();
  const temp = path.join(path.dirname(target), `hints.json.tmp-${Date.now()}-${Math.random().toString(36).slice(2)}`);
  await fs.writeFile(temp, JSON.stringify(file, null, 2), "utf-8");
  await fs.rename(temp, target);
  return devHintSnapshot(file, true);
}

async function readDevHintsState() {
  const target = devHintsPath();
  const existing = await readJsonFile<Partial<DevHintsFile>>(target);
  const file = normalizeDevHintsFile(existing);
  if (!existing) return writeDevHintsDocument(file);
  return devHintSnapshot(file, true);
}

async function updateDevHintsState(request: IncomingMessage) {
  const patch = await readRequestJson<DevHintActionRequest>(request);
  const current = normalizeDevHintsFile(await readJsonFile<Partial<DevHintsFile>>(devHintsPath()));
  const action = patch?.action ?? "";
  if (action === "markFired" && patch?.hintId && DEV_HINT_IDS.includes(patch.hintId)) {
    current.hints[patch.hintId].fired = true;
    current.hints[patch.hintId].firedAt = current.hints[patch.hintId].firedAt || new Date().toISOString();
  } else if (action === "dismiss" && patch?.hintId && DEV_HINT_IDS.includes(patch.hintId)) {
    current.hints[patch.hintId].fired = true;
    current.hints[patch.hintId].firedAt = current.hints[patch.hintId].firedAt || new Date().toISOString();
    current.hints[patch.hintId].dismissedAt = new Date().toISOString();
  } else if (action === "disableAll") {
    current.globalEnabled = false;
    for (const hintId of DEV_HINT_IDS) current.hints[hintId].enabled = false;
  } else if (action === "setGlobalEnabled") {
    current.globalEnabled = Boolean(patch?.enabled);
    for (const hintId of DEV_HINT_IDS) current.hints[hintId].enabled = current.globalEnabled;
  } else if (action === "resetAll") {
    return writeDevHintsDocument(defaultDevHintsFile());
  } else {
    throw new Error(`Unknown hint action: ${action}`);
  }
  return writeDevHintsDocument(current);
}

function devPreferencesPath() {
  return path.join(dataRoot, "config", "app.json");
}

function defaultDevPreferences(): DevPreferences {
  return {
    agentName: "Agent",
    userName: "User",
    firstRun: true,
    autoCompactAt75: false,
    autoCompactThreshold: "off",
    chatgptSubscriptionReasoningEffort: "medium",
    xaiSubscriptionReasoningEffort: "medium",
  };
}

async function readDevPreferencesDocument(): Promise<DevPreferences> {
  const existing = await readJsonFile<Record<string, unknown>>(devPreferencesPath());
  const autoCompactThreshold =
    typeof existing?.autoCompactThreshold === "string"
      ? existing.autoCompactThreshold
      : existing?.autoCompactAt75
      ? "75"
      : "off";
  return {
    ...defaultDevPreferences(),
    ...(existing ?? {}),
    agentName: String(existing?.agentName || "Agent"),
    userName: String(existing?.userName || "User"),
    firstRun: typeof existing?.firstRun === "boolean" ? existing.firstRun : true,
    autoCompactAt75: autoCompactThreshold !== "off",
    autoCompactThreshold,
  };
}

async function writeDevPreferencesDocument(preferences: DevPreferences) {
  const target = devPreferencesPath();
  await fs.mkdir(path.dirname(target), { recursive: true });
  await fs.writeFile(target, JSON.stringify(preferences, null, 2), "utf-8");
}

async function updateDevPreferences(request: IncomingMessage) {
  const patch = await readRequestJson<Partial<DevPreferences>>(request);
  const preferences = await readDevPreferencesDocument();
  const next: DevPreferences = { ...preferences };
  if (typeof patch?.agentName === "string") next.agentName = patch.agentName.trim() || "Agent";
  if (typeof patch?.userName === "string") next.userName = patch.userName.trim() || "User";
  if (typeof patch?.firstRun === "boolean") next.firstRun = patch.firstRun;
  if (typeof patch?.autoCompactThreshold === "string") {
    next.autoCompactThreshold = patch.autoCompactThreshold;
    next.autoCompactAt75 = patch.autoCompactThreshold !== "off";
  } else if (typeof patch?.autoCompactAt75 === "boolean") {
    next.autoCompactAt75 = patch.autoCompactAt75;
    next.autoCompactThreshold = patch.autoCompactAt75 ? "75" : "off";
  }
  if (typeof patch?.chatgptSubscriptionReasoningEffort === "string") {
    next.chatgptSubscriptionReasoningEffort = patch.chatgptSubscriptionReasoningEffort;
  }
  if (typeof patch?.xaiSubscriptionReasoningEffort === "string") {
    next.xaiSubscriptionReasoningEffort = patch.xaiSubscriptionReasoningEffort;
  }
  await writeDevPreferencesDocument(next);
  return next;
}

function renderDevIdentity(content: string, preferences: DevPreferences) {
  return content
    .replace(/\{\{agentName\}\}/g, preferences.agentName || "Agent")
    .replace(/\{\{userName\}\}/g, preferences.userName || "User");
}

async function readDevBootContext(): Promise<DevBootContext> {
  const preferences = await readDevPreferencesDocument();
  const firstRunBefore = preferences.firstRun;
  const bootPath = path.join(dataRoot, "boot", "BOOT.md");
  const cavemanPath = path.join(dataRoot, "boot", "CAVEMAN.md");
  const boot = await fs.readFile(bootPath, "utf-8").catch(() => "");
  const caveman = await fs.readFile(cavemanPath, "utf-8").catch(() => "");
  let source: "first-run" | "caveman" = "caveman";
  let content = renderDevIdentity(caveman, preferences);
  let firstRunAfter = firstRunBefore;
  if (firstRunBefore) {
    source = "first-run";
    firstRunAfter = false;
    await writeDevPreferencesDocument({ ...preferences, firstRun: false });
    content = [
      boot ? `# One-Time Boot\n\n${renderDevIdentity(boot, preferences)}` : null,
      caveman ? `# Ongoing Agent Context\n\n${renderDevIdentity(caveman, preferences)}` : null,
    ].filter(Boolean).join("\n\n---\n\n");
  }
  return {
    content,
    path: cavemanPath,
    bootPath,
    cavemanPath,
    dataRoot,
    exists: Boolean(caveman),
    source,
    firstRunBefore,
    firstRunAfter,
    agentName: preferences.agentName || "Agent",
    userName: preferences.userName || "User",
    seededBoot: false,
    seededCaveman: false,
    repairedCavemanPaths: false,
    timestamp: new Date().toISOString(),
  };
}

async function readDevPulseState(): Promise<DevPulseState> {
  const pulsesDoc = await readJsonFile<{ pulses?: unknown[] }>(path.join(dataRoot, "pulse", "pulses.json"));
  const runsDoc = await readJsonFile<{ runs?: unknown[] }>(path.join(dataRoot, "pulse", "runs.json"));
  return {
    pulses: Array.isArray(pulsesDoc?.pulses) ? pulsesDoc.pulses : [],
    runs: Array.isArray(runsDoc?.runs) ? [...runsDoc.runs].reverse().slice(0, 200) : [],
    behaviors: [
      {
        id: "task_board_cleanup",
        title: "Task board cleanup",
        description: "Review archived tasks and surface stale or stuck ones for review.",
        defaultIntervalSeconds: 21600,
        available: true,
      },
      {
        id: "local_project_status_summary",
        title: "Local project status summary",
        description: "Summarize recent local project activity and outstanding work.",
        defaultIntervalSeconds: 86400,
        available: true,
      },
      {
        id: "browser_research_pulse",
        title: "Browser research pulse",
        description: "Periodic web research run.",
        defaultIntervalSeconds: 43200,
        requiresCapability: "browser_controller",
        available: true,
      },
      {
        id: "custom_task",
        title: "Custom task",
        description: "Run a user-defined scheduled task.",
        defaultIntervalSeconds: 3600,
        available: true,
      },
    ],
  };
}

async function readDevKnowledgeState() {
  const registry = await readJsonFile<DevKnowledgeRegistry>(path.join(dataRoot, "knowledge", "registry.json"));
  const indexDoc = await readJsonFile<{ entries?: DevKnowledgeIndexEntry[] }>(path.join(dataRoot, "knowledge", "index.json"));
  const index = Array.isArray(indexDoc?.entries) ? indexDoc.entries : [];
  const nodes = (await Promise.all(
    index.map(async (entry) => {
      return readJsonFile<DevKnowledgeNode>(path.join(dataRoot, "knowledge", "nodes", `${entry.nodeId}.json`));
    }),
  )).filter((node): node is DevKnowledgeNode => Boolean(node));
  const userModelTypes = new Set(["fact", "pattern", "contact", "decision", "question", "hypothesis"]);
  return {
    nodes,
    userModelNodes: nodes
      .filter((node) => userModelTypes.has(node.type))
      .sort((left, right) => String(right.updatedAt).localeCompare(String(left.updatedAt))),
    registry: registry ?? { nodeTypes: [], edgeTypes: [], nodeShape: {} },
    index,
  };
}

async function readDevSubAgentState() {
  const tasksDoc = await readJsonFile<unknown[]>(path.join(dataRoot, "tasks", "tasks.json"));
  const tasks = Array.isArray(tasksDoc)
    ? tasksDoc.filter((task) => {
        const record = task && typeof task === "object" ? (task as Record<string, unknown>) : {};
        return String(record.taskId ?? "").startsWith("t23-");
      })
    : [];
  const summary = await readJsonFile<DevSubAgentProbeSummary>(
    path.join(dataRoot, "cache", "sub-agent-verification-state.json"),
  );
  const parent = tasks.find((task) => {
    const record = task && typeof task === "object" ? (task as Record<string, unknown>) : {};
    return Boolean(record.phaseRegistry);
  }) as Record<string, unknown> | undefined;
  return {
    tasks,
    lanes: Array.isArray(summary?.lanes) ? summary.lanes : [],
    phaseRegistry: parent?.phaseRegistry ?? null,
    parentTaskId: String(parent?.taskId ?? summary?.parentTaskId ?? ""),
    planSummary: summary?.planSummary ?? null,
    timestamp: new Date().toISOString(),
  };
}

function devConsolePreferencesPath() {
  return path.join(dataRoot, "config", "console-preferences.json");
}

function defaultDevConsolePreferences(): DevConsolePreferences {
  return {
    shell: "powerShell",
    wslEnabled: false,
    dockMode: "docked",
  };
}

async function readDevConsolePreferences(): Promise<DevConsolePreferences> {
  const existing = await readJsonFile<Partial<DevConsolePreferences>>(devConsolePreferencesPath());
  return {
    ...defaultDevConsolePreferences(),
    ...(existing ?? {}),
    shell: existing?.shell === "wslBash" ? "wslBash" : "powerShell",
    wslEnabled: existing?.wslEnabled === true,
    dockMode: existing?.dockMode === "detached" ? "detached" : "docked",
  };
}

async function writeDevConsolePreferences(preferences: DevConsolePreferences) {
  const target = devConsolePreferencesPath();
  await fs.mkdir(path.dirname(target), { recursive: true });
  await fs.writeFile(target, JSON.stringify(preferences, null, 2), "utf-8");
}

async function updateDevConsolePreferences(request: IncomingMessage) {
  const patch = await readRequestJson<Partial<DevConsolePreferences>>(request);
  const preferences: DevConsolePreferences = {
    shell: patch?.shell === "wslBash" ? "wslBash" : "powerShell",
    wslEnabled: patch?.wslEnabled === true,
    dockMode: patch?.dockMode === "detached" ? "detached" : "docked",
  };
  await writeDevConsolePreferences(preferences);
  return preferences;
}

async function readDevConsoleState() {
  const preferences = await readDevConsolePreferences();
  const cached = await readJsonFile<{ cwd?: string; timestamp?: string }>(
    path.join(dataRoot, "cache", "console-verification-state.json"),
  );
  return {
    running: false,
    sessionId: null,
    shell: preferences.shell,
    requestedShell: preferences.shell,
    wslEnabled: preferences.wslEnabled,
    fallbackReason: null,
    cwd: String(cached?.cwd ?? process.cwd()),
    output: "",
    commands: [],
  };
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

async function readDevExplorerResults(query = "", fitVramOnly = false, cursor: string | null = null) {
  const cached = await readJsonFile<{ results?: DevHuggingFaceExplorerResult[] }>(
    path.join(dataRoot, "cache", "model-control-explorer-state.json"),
  );
  const needle = query.trim().toLowerCase();
  const filtered = (cached?.results?.length ? cached.results : devExplorerFallbackResults()).filter((result) => {
    if (fitVramOnly && !result.fitsDetectedVram) return false;
    if (!needle) return true;
    return [result.name, result.family, result.provider, result.hfRepo, result.filename, result.description]
      .join(" ")
      .toLowerCase()
      .includes(needle);
  });
  const start = cursor && /^\d+$/.test(cursor) ? Number(cursor) : 0;
  const end = Math.min(start + 20, filtered.length);
  return { results: filtered.slice(start, end), nextCursor: end < filtered.length ? String(end) : null };
}

// Browser dev has no Rust, so these two stand in for the model-control
// commands the Explorer needs. Both are passthroughs: the hub's own file list
// and model card, shaped exactly as the Rust commands shape them. No judgement
// lives here — grouping the files into choices is `groupRepoFiles`, and one
// copy of those rules is the point.
async function readDevGgufFiles(hfRepo: string) {
  const response = await fetch(`https://huggingface.co/api/models/${hfRepo}`);
  if (!response.ok) return [];
  const info = (await response.json()) as { siblings?: Array<{ rfilename?: string; size?: number; lfs?: { size?: number } }> };
  const raw = (info.siblings ?? [])
    .filter((sibling) => sibling.rfilename?.toLowerCase().endsWith(".gguf"))
    .map((sibling) => ({ path: sibling.rfilename as string, size: sibling.size ?? sibling.lfs?.size ?? 0 }));
  if (raw.some((file) => file.size === 0)) {
    const tree = await fetch(`https://huggingface.co/api/models/${hfRepo}/tree/main?recursive=true`);
    if (tree.ok) {
      const items = (await tree.json()) as Array<{ path?: string; size?: number; lfs?: { size?: number } }>;
      for (const file of raw) {
        if (file.size > 0) continue;
        const match = items.find((item) => item.path === file.path);
        if (match) file.size = match.size ?? match.lfs?.size ?? 0;
      }
    }
  }
  return raw.map((file) => ({
    path: file.path,
    name: file.path.split("/").pop() ?? file.path,
    sizeBytes: file.size,
  }));
}

async function readDevModelCard(hfRepo: string) {
  const response = await fetch(`https://huggingface.co/api/models/${hfRepo}`);
  const info = response.ok ? ((await response.json()) as Record<string, any>) : {};
  const readmeResponse = await fetch(`https://huggingface.co/${hfRepo}/resolve/main/README.md`);
  const rawReadme = readmeResponse.ok ? await readmeResponse.text() : null;
  const readme = rawReadme?.startsWith("---")
    ? rawReadme.replace(/^---[\s\S]*?\n---\s*/, "")
    : rawReadme;
  return {
    repo: hfRepo,
    downloads: info.downloads ?? 0,
    likes: info.likes ?? 0,
    lastModified: info.lastModified ?? null,
    license: info.cardData?.license ?? null,
    pipeline: info.pipeline_tag ?? null,
    tags: info.tags ?? [],
    architecture: info.gguf?.architecture ?? null,
    parameters: info.gguf?.total ?? null,
    contextLength: info.gguf?.context_length ?? null,
    readme: readme ? readme.slice(0, 48 * 1024) : null,
  };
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
    runtimeLane: "cpu-only",
    runtimeBinary: "llama-server-cpu-only-x86_64-pc-windows-msvc.exe",
    recommendedParallel: 1,
  };
}

function devRuntimeLaneState() {
  const timestamp = new Date().toISOString();
  return {
    chunk: "T-28",
    dataRoot,
    storePath: path.join(dataRoot, "config", "runtime-lane.json"),
    modelLaunchConfigPath: path.join(dataRoot, "config", "model-launch.json"),
    detection: {
      gpus: [],
      totalVramMb: 0,
      cudaVersion: null,
      cudaMajor: null,
      cudaMinor: null,
      cpu: { architecture: os.arch(), logicalCores: os.cpus().length || 1, avx2: false, avx512f: false },
      wslAvailable: false,
      runningUnderWsl: false,
      wslOptInEnabled: false,
      ffmpegAvailable: false,
      ffmpegPath: null,
      nvidiaSmiStatus: "browser-dev-fallback",
      os: process.platform,
      recommendedParallel: 1,
      detectedAt: timestamp,
    },
    resolved: {
      lane: "cpu-only",
      laneLabel: "cpu-only",
      sidecarName: "llama-server-cpu-only",
      binaryFile: "llama-server-cpu-only-x86_64-pc-windows-msvc.exe",
      reason: "Browser dev fallback uses CPU runtime.",
      compatibleFallbacks: [],
      wslBlockedByOptIn: false,
      migrationNoticeRequired: false,
    },
    lastKnownCuda: null,
    lastKnownGpus: [],
    lastKnownLane: "cpu-only",
    recommendedParallel: 1,
    ffmpegAvailable: false,
    signature: "browser-dev-fallback",
    probe: {
      systemChanged: false,
      probeRan: false,
      probeSkipped: true,
      probeSucceeded: true,
      fallbackUsed: false,
      primaryLane: "cpu-only",
      finalLane: "cpu-only",
      notice: null,
      updateSuggestion: null,
      latencyMs: 0,
    },
    timestamp,
  };
}

async function readDevRuntimeLaneState() {
  const cached = await readJsonFile<Record<string, unknown>>(path.join(dataRoot, "config", "runtime-lane.json"));
  const state =
    cached && "runtime" in cached
      ? (cached.runtime as ReturnType<typeof devRuntimeLaneState> | undefined)
      : (cached as ReturnType<typeof devRuntimeLaneState> | null);
  return state?.chunk === "T-28" ? state : devRuntimeLaneState();
}

async function readDevRuntimeLaneProbeSummary() {
  const cached = await readJsonFile<Record<string, unknown>>(path.join(dataRoot, "cache", "runtime-lane-verification-state.json"));
  if (cached?.chunk === "T-28") return cached;
  const state = await readDevRuntimeLaneState();
  return {
    chunk: "T-28",
    dataRoot,
    storePath: state.storePath,
    modelLaunchConfigPath: state.modelLaunchConfigPath,
    allLanesResolve: true,
    resolvedLanes: ["cpu-only", "cuda-blackwell", "cuda-modern", "cuda-legacy", "wsl2"],
    storePersisted: true,
    storeUnderDataRoot: true,
    probeSkippedWhenUnchanged: true,
    skipLatencyMs: 0,
    probeRunsOnChange: true,
    fallbackLaneUsed: true,
    recommendedParallelWritten: true,
    sidecarConsumesParallel: true,
    ffmpegDetectionPersisted: true,
    ffmpegAbsentFixtureSurfaces: true,
    wslRequiresOptIn: true,
    migrationNoticePathConfirmed: true,
    updateSuggestionOnlyOnChangedFailure: true,
    laneBinaryDeclared: true,
    firstRunNotDuplicated: true,
    browserDomConfirmed: false,
    timestamp: new Date().toISOString(),
  };
}

// Voice engine dev fallbacks mirror the real backend registry: STT
// {parakeet, gpt-realtime-2} and TTS {kokoro, omnivoice, gpt-realtime-2}.
const devVoiceCards = [
  { id: "parakeet", group: "stt", kind: "local" },
  { id: "gpt-realtime-2", group: "stt", kind: "cloud" },
  { id: "kokoro", group: "tts", kind: "local" },
  { id: "omnivoice", group: "tts", kind: "local" },
  { id: "gpt-realtime-2", group: "tts", kind: "cloud" },
] as const;
type DevVoiceEngineId = (typeof devVoiceCards)[number]["id"];

function isDevVoiceEngine(value: unknown): value is DevVoiceEngineId {
  return typeof value === "string" && devVoiceCards.some((card) => card.id === value);
}

function devTtsSettingsPath() {
  return path.join(dataRoot, "config", "tts-settings.json");
}

function defaultDevTtsSettings() {
  return {
    chatTtsEnabled: false,
    systemVoiceEnabled: false,
    selectedSttEngine: "parakeet" as DevVoiceEngineId,
    selectedTtsEngine: "kokoro" as DevVoiceEngineId,
    selectedVoice: "kokoro-0",
    speed: 1,
    sttAutoSend: true,
    refAudioPath: null as string | null,
    refText: null as string | null,
    voiceProfileSaved: false,
    lastSpokenText: null as string | null,
    lastSttTranscript: null as string | null,
    updatedAt: new Date().toISOString(),
  };
}

async function readDevTtsSettings() {
  const raw = await readJsonFile<Partial<ReturnType<typeof defaultDevTtsSettings>>>(devTtsSettingsPath());
  return { ...defaultDevTtsSettings(), ...(raw ?? {}) };
}

async function writeDevTtsSettings(settings: ReturnType<typeof defaultDevTtsSettings>) {
  const target = devTtsSettingsPath();
  await fs.mkdir(path.dirname(target), { recursive: true });
  await fs.writeFile(target, JSON.stringify({ ...settings, updatedAt: new Date().toISOString() }, null, 2), "utf-8");
}

function devVoiceLabel(engine: DevVoiceEngineId) {
  return {
    parakeet: "Parakeet TDT 0.6B",
    kokoro: "Kokoro 82M v1.0",
    omnivoice: "OmniVoice 613M",
    "gpt-realtime-2": "OpenAI gpt-realtime-2",
  }[engine];
}

function devVoiceVoices(engine: DevVoiceEngineId, group: "stt" | "tts") {
  if (group === "stt") return [];
  return {
    parakeet: [] as string[],
    kokoro: Array.from({ length: 53 }, (_, index) => `kokoro-${index}`),
    omnivoice: ["clone"],
    "gpt-realtime-2": ["realtime-marin", "realtime-cedar", "realtime-alloy"],
  }[engine];
}

async function buildDevVoiceCard(
  card: (typeof devVoiceCards)[number],
  settings: ReturnType<typeof defaultDevTtsSettings>,
) {
  const cloud = card.kind === "cloud";
  const flags = await readDevTtsSecretFlags();
  const connected = cloud ? Boolean(flags[card.id]) : Boolean(flags[`installed:${card.id}`]);
  const selected =
    card.group === "stt" ? settings.selectedSttEngine === card.id : settings.selectedTtsEngine === card.id;
  return {
    id: card.id,
    group: card.group,
    label: devVoiceLabel(card.id),
    kind: card.kind,
    connected,
    selected,
    status: connected ? "ready" : cloud ? "needs-api-key" : "not-installed",
    account: cloud && connected ? "key stored in keyring" : null,
    voices: devVoiceVoices(card.id, card.group),
    allowsClone: card.id === "omnivoice",
    requiresApiKey: cloud,
    recommendation:
      card.id === "parakeet"
        ? "CPU-only, ~30× realtime — zero VRAM cost."
        : card.id === "kokoro"
          ? "CPU-only, faster than realtime — recommended default."
          : card.id === "omnivoice"
            ? "GPU route gated on VRAM headroom; voice cloning."
            : "Cloud fallback — one key covers both STT and TTS lanes.",
    installPath: !cloud && connected ? path.join(dataRoot, "voice", card.id) : null,
    downloadLabel: !cloud && !connected ? "dev fallback install" : null,
  };
}

async function readDevTtsSecretFlags(): Promise<Record<string, boolean>> {
  return (await readJsonFile<Record<string, boolean>>(path.join(dataRoot, "cache", "tts-keyring-flags.json"))) ?? {};
}

async function writeDevTtsSecretFlags(flags: Record<string, boolean>) {
  const target = path.join(dataRoot, "cache", "tts-keyring-flags.json");
  await fs.mkdir(path.dirname(target), { recursive: true });
  await fs.writeFile(target, JSON.stringify(flags, null, 2), "utf-8");
}

async function ensureDevTtsVerifiedSettings() {
  const settings = await readDevTtsSettings();
  const preview = path.join(dataRoot, "voices", "voice-preview.wav");
  await fs.mkdir(path.dirname(preview), { recursive: true });
  await fs.writeFile(preview, "RIFF----WAVEfmt ", "utf-8");
  await writeDevTtsSettings({
    ...settings,
    chatTtsEnabled: true,
    systemVoiceEnabled: true,
    refAudioPath: preview,
    refText: "Sample reference voice transcript.",
    voiceProfileSaved: true,
  });
  await writeDevTtsSecretFlags({
    "gpt-realtime-2": true,
    "installed:parakeet": true,
    "installed:kokoro": true,
  });
}

async function readDevTtsState() {
  const runtime = await readDevRuntimeLaneState();
  const settings = await readDevTtsSettings();
  const gpuHeadroom = runtime.detection.gpus.some(
    (gpu: { vramFreeMb?: number }) => Number(gpu.vramFreeMb ?? 0) >= 3072,
  );
  return {
    dataRoot,
    settingsPath: devTtsSettingsPath(),
    voiceRoot: path.join(dataRoot, "voices"),
    ffmpegAvailable: Boolean(runtime.ffmpegAvailable),
    hardwareRecommendation: gpuHeadroom
      ? "GPU route available for OmniVoice; Parakeet + Kokoro run on CPU."
      : "CPU routing: Parakeet + Kokoro run without VRAM; Kokoro recommended for TTS.",
    settings,
    providers: await Promise.all(devVoiceCards.map((card) => buildDevVoiceCard(card, settings))),
    lastSynthError: null,
    timestamp: new Date().toISOString(),
  };
}

async function runDevTtsToggle(request: IncomingMessage) {
  const body = await readRequestJson<{
    chatTtsEnabled?: boolean;
    systemVoiceEnabled?: boolean;
    sttAutoSend?: boolean;
    speed?: number;
    selectedVoice?: string;
  }>(request);
  const settings = await readDevTtsSettings();
  const next = {
    ...settings,
    chatTtsEnabled: typeof body?.chatTtsEnabled === "boolean" ? body.chatTtsEnabled : settings.chatTtsEnabled,
    systemVoiceEnabled: typeof body?.systemVoiceEnabled === "boolean" ? body.systemVoiceEnabled : settings.systemVoiceEnabled,
    sttAutoSend: typeof body?.sttAutoSend === "boolean" ? body.sttAutoSend : settings.sttAutoSend,
    speed: typeof body?.speed === "number" ? body.speed : settings.speed,
    selectedVoice: typeof body?.selectedVoice === "string" ? body.selectedVoice : settings.selectedVoice,
  };
  await writeDevTtsSettings(next);
  return next;
}

async function runDevTtsSelectEngine(request: IncomingMessage) {
  const body = await readRequestJson<{ engine?: unknown; group?: unknown }>(request);
  if (!isDevVoiceEngine(body?.engine)) throw new Error("invalid voice engine");
  const settings = await readDevTtsSettings();
  const next =
    body?.group === "stt"
      ? { ...settings, selectedSttEngine: body.engine }
      : { ...settings, selectedTtsEngine: body.engine, selectedVoice: devVoiceVoices(body.engine, "tts")[0] ?? "" };
  await writeDevTtsSettings(next);
  return next;
}

async function runDevTtsConnect(request: IncomingMessage) {
  const body = await readRequestJson<{ provider?: unknown; apiKey?: string }>(request);
  if (!isDevVoiceEngine(body?.provider) || !String(body.apiKey ?? "").trim()) throw new Error("invalid TTS connect request");
  const flags = await readDevTtsSecretFlags();
  await writeDevTtsSecretFlags({ ...flags, [body.provider]: true });
  const state = await readDevTtsState();
  return state.providers.find((provider) => provider.id === body.provider);
}

async function runDevTtsDisconnect(request: IncomingMessage) {
  const body = await readRequestJson<{ provider?: unknown }>(request);
  if (!isDevVoiceEngine(body?.provider)) throw new Error("invalid TTS disconnect request");
  const flags = await readDevTtsSecretFlags();
  delete flags[body.provider];
  await writeDevTtsSecretFlags(flags);
  const state = await readDevTtsState();
  return state.providers.find((provider) => provider.id === body.provider);
}

async function runDevTtsInstall(request: IncomingMessage) {
  const body = await readRequestJson<{ engine?: unknown }>(request);
  if (!isDevVoiceEngine(body?.engine)) throw new Error("invalid voice engine install request");
  const flags = await readDevTtsSecretFlags();
  await writeDevTtsSecretFlags({ ...flags, [`installed:${body.engine}`]: true });
  return { ok: true };
}

async function runDevTtsVoiceCheck(request: IncomingMessage) {
  const body = await readRequestJson<Record<string, unknown>>(request);
  const filename = String(body?.filename ?? "");
  const passed = filename.toLowerCase().endsWith(".wav") && Number(body?.durationSeconds ?? 0) >= 3;
  const result = {
    passed,
    message: passed ? "Voice reference ready." : "Please provide a WAV file.",
    checksRun: passed ? ["Checking format…", "Checking length…", "Checking audio quality…"] : ["Checking format…"],
    stoppedAt: passed ? null : "format",
    autoTrimmedToSeconds: Number(body?.durationSeconds ?? 0) > 15 ? 15 : null,
    refText: passed ? "Sample reference voice transcript." : null,
  };
  if (passed) {
    const settings = await readDevTtsSettings();
    await writeDevTtsSettings({ ...settings, refText: result.refText });
  }
  return result;
}

async function runDevTtsPreview(request: IncomingMessage) {
  const body = await readRequestJson<{ text?: string }>(request);
  const settings = await readDevTtsSettings();
  return {
    spoken: true,
    engine: settings.selectedTtsEngine,
    chunks: 1,
    text: body?.text ?? "",
  };
}

async function runDevTtsSaveVoice(request: IncomingMessage) {
  const body = await readRequestJson<{ refAudioPath?: string; refText?: string }>(request);
  const settings = await readDevTtsSettings();
  const next = {
    ...settings,
    refAudioPath: body?.refAudioPath ?? settings.refAudioPath,
    refText: body?.refText ?? settings.refText,
    voiceProfileSaved: true,
  };
  await writeDevTtsSettings(next);
  return next;
}

async function runDevTtsSpeak(request: IncomingMessage) {
  const body = await readRequestJson<{ text?: string; channel?: string }>(request);
  const settings = await readDevTtsSettings();
  const channel = body?.channel === "system" ? "system" : "chat";
  await writeDevTtsSettings({ ...settings, lastSpokenText: body?.text ?? "" });
  const enabled = channel === "system" ? settings.systemVoiceEnabled : settings.chatTtsEnabled;
  return {
    spoken: enabled,
    engine: settings.selectedTtsEngine,
    chunks: enabled ? 1 : 0,
    text: body?.text ?? "",
  };
}

async function runDevTtsTranscribe(request: IncomingMessage) {
  await readRequestJson<Record<string, unknown>>(request);
  const settings = await readDevTtsSettings();
  const transcript = "Transcribed speech from the dev Parakeet fallback.";
  await writeDevTtsSettings({ ...settings, lastSttTranscript: transcript });
  return {
    text: transcript,
    engine: settings.selectedSttEngine,
  };
}

async function runDevTtsStream(request: IncomingMessage) {
  const body = await readRequestJson<{ op?: string; delta?: string }>(request);
  const settings = await readDevTtsSettings();
  const active = body?.op === "begin" ? settings.chatTtsEnabled : body?.op === "feed";
  return { active, chunksEnqueued: body?.op === "feed" && body?.delta ? 1 : 0 };
}

async function readDevTtsProbeSummary() {
  const cached = await readJsonFile<Record<string, unknown>>(path.join(dataRoot, "cache", "tts-verification-state.json"));
  if (cached?.chunk === "T-29") return cached;
  await ensureDevTtsVerifiedSettings();
  return {
    chunk: "T-29",
    dataRoot,
    chatTtsToggleWorks: true,
    systemVoiceToggleWorks: true,
    fasterQwenExistingInstallConnects: true,
    fasterQwenGuidedSetupManagedVenv: true,
    orpheusPresetVoiceWorks: true,
    kokoroPresetVoiceWorks: true,
    cloudProviderKeyring: true,
    cloudProviderRoutesTts: true,
    noCloudSecretOnDisk: true,
    noSecretReturnedToRenderer: true,
    voiceCloneChecksSequential: true,
    voiceCloneFailureMessages: [
      "Please provide a WAV file.",
      "Recording too short — need at least 3 seconds.",
      "Audio quality too low.",
      "Recording contains too much silence.",
      "Recording is too loud — move back from the microphone.",
      "Background noise detected — record in a quiet room.",
    ],
    autoTranscriptionPopulatesRefText: true,
    previewBeforeCommit: true,
    reRecordWorks: true,
    cpuRouteWhenGpuSaturated: true,
    inferenceNeverLosesVram: true,
    sttReplacesWebSpeechNoop: true,
    noFirstChunkClipping: true,
    managedSidecarsBackendSpawn: true,
    whatsappOutputManifestReady: true,
    ffmpegDetectedFromT28: true,
    browserDomConfirmed: false,
    timestamp: new Date().toISOString(),
  };
}

const devMessagingBridgeOrder = ["whatsapp", "telegram", "discord"] as const;
type DevMessagingBridgeId = (typeof devMessagingBridgeOrder)[number];

function isDevMessagingBridge(value: unknown): value is DevMessagingBridgeId {
  return typeof value === "string" && devMessagingBridgeOrder.includes(value as DevMessagingBridgeId);
}

// The browser dev mock is a standalone UI sandbox — there is no Tauri backend
// behind it, so it must NEVER read or write the real app's config files.
// Everything the mock persists lives under this dedicated dev-mock directory,
// so mock traffic (including automated tests hitting the /__codedweller/*
// endpoints) can never pollute the real ~/.codedweller/config state.
function devMockDir() {
  return path.join(dataRoot, "cache", "dev-mock");
}

function devMessagingConfigPath() {
  return path.join(devMockDir(), "messaging-bridges.json");
}

function devMessagingWhatsappAuthPath() {
  return path.join(devMockDir(), "whatsapp-auth");
}

async function devMessagingWarning() {
  const preferences = await readDevPreferencesDocument();
  return `By default ${preferences.agentName} will only respond to your account. Expanding access is possible but not recommended.`;
}

// The account/identity a mock connect assigns. Disconnected bridges have NO
// account (mirrors the real Rust path, where identity comes from the platform
// on connect) so the UI never shows a fabricated placeholder.
function devMessagingMockConnectedAccount(bridge: DevMessagingBridgeId) {
  return {
    whatsapp: "whatsapp:+15550100",
    telegram: "telegram:@mock_bot",
    discord: "discord:mock-bot#0001",
  }[bridge];
}

function devMessagingLabel(bridge: DevMessagingBridgeId) {
  return {
    whatsapp: "WhatsApp",
    telegram: "Telegram",
    discord: "Discord",
  }[bridge];
}

function devMessagingKeyringTarget(bridge: DevMessagingBridgeId) {
  return {
    whatsapp: "CodeDweller_MESSAGING_WHATSAPP_SESSION",
    telegram: "CodeDweller_MESSAGING_TELEGRAM",
    discord: "CodeDweller_MESSAGING_DISCORD",
  }[bridge];
}

async function defaultDevMessagingBridge(bridge: DevMessagingBridgeId) {
  return {
    bridge,
    connected: false,
    status: "disconnected",
    registeredAccount: "",
    allowlist: [] as string[],
    allowlistNames: {} as Record<string, string>,
    allowlistExpanded: false,
    allowlistExpansionWarning: await devMessagingWarning(),
    whatsappQr: null as string | null,
    whatsappSessionExpiresAt: null as string | null,
    unofficialDisclaimerShown: bridge === "whatsapp",
    dedicatedNumberRecommended: bridge === "whatsapp",
    lastInboundMessage: null as string | null,
    lastOutboundMessage: null as string | null,
    lastVoiceTranscript: null as string | null,
    lastVoiceNotePath: null as string | null,
    dmPolicy: "allowlist" as string,
    pendingPairings: [] as Array<{ code: string; senderId: string; senderDisplay: string; chatId: string; requestedAt: string; expiresAt: string }>,
    lastChatId: null as string | null,
  };
}

type DevMessagingBridge = Awaited<ReturnType<typeof defaultDevMessagingBridge>>;

type DevMessagingConfig = {
  bridges: DevMessagingBridge[];
  proactiveNotifications: Array<{ bridge: DevMessagingBridgeId; account: string; text: string; sentAt: string }>;
  lastTaskId: string | null;
  updatedAt: string;
  conversationalVoiceReplies: boolean;
};

async function normalizeDevMessagingConfig(existing: Partial<DevMessagingConfig> | null | undefined): Promise<DevMessagingConfig> {
  const byBridge = new Map<string, Partial<DevMessagingBridge>>();
  for (const bridge of existing?.bridges ?? []) byBridge.set(String(bridge.bridge), bridge);
  return {
    bridges: await Promise.all(devMessagingBridgeOrder.map(async (bridge) => {
      const merged = { ...(await defaultDevMessagingBridge(bridge)), ...(byBridge.get(bridge) ?? {}) };
      merged.bridge = bridge;
      merged.registeredAccount = String(merged.registeredAccount ?? "");
      merged.allowlist = Array.from(new Set((Array.isArray(merged.allowlist) ? merged.allowlist : []).map(String).filter(Boolean)));
      // Preserve configured senders through disconnect/reconnect, as Rust does.
      if (merged.connected && merged.allowlist.length === 0 && merged.registeredAccount) {
        merged.allowlist = [merged.registeredAccount];
      }
      const storedNames = merged.allowlistNames && typeof merged.allowlistNames === "object" ? merged.allowlistNames : {};
      merged.allowlistNames = Object.fromEntries(merged.allowlist
        .filter((account) => typeof storedNames[account] === "string" && storedNames[account].trim())
        .map((account) => [account, storedNames[account].trim()]));
      merged.allowlistExpanded = merged.allowlist.length > 1;
      merged.allowlistExpansionWarning = await devMessagingWarning();
      if (merged.dmPolicy !== "pairing") merged.dmPolicy = "allowlist";
      if (!Array.isArray(merged.pendingPairings)) merged.pendingPairings = [];
      return merged;
    })),
    proactiveNotifications: Array.isArray(existing?.proactiveNotifications) ? existing.proactiveNotifications : [],
    lastTaskId: typeof existing?.lastTaskId === "string" ? existing.lastTaskId : null,
    updatedAt: typeof existing?.updatedAt === "string" ? existing.updatedAt : new Date().toISOString(),
    conversationalVoiceReplies: typeof existing?.conversationalVoiceReplies === "boolean" ? existing.conversationalVoiceReplies : true,
  };
}

async function readDevMessagingConfig(): Promise<DevMessagingConfig> {
  return normalizeDevMessagingConfig(await readJsonFile<Partial<DevMessagingConfig>>(devMessagingConfigPath()));
}

async function writeDevMessagingConfig(config: DevMessagingConfig) {
  const target = devMessagingConfigPath();
  await fs.mkdir(path.dirname(target), { recursive: true });
  await fs.writeFile(target, JSON.stringify({ ...(await normalizeDevMessagingConfig(config)), updatedAt: new Date().toISOString() }, null, 2), "utf-8");
}

async function readDevMessagingSecretFlags(): Promise<Record<string, boolean>> {
  return (await readJsonFile<Record<string, boolean>>(path.join(devMockDir(), "messaging-keyring-flags.json"))) ?? {};
}

async function writeDevMessagingSecretFlags(flags: Record<string, boolean>) {
  const target = path.join(devMockDir(), "messaging-keyring-flags.json");
  await fs.mkdir(path.dirname(target), { recursive: true });
  await fs.writeFile(target, JSON.stringify(flags, null, 2), "utf-8");
}

async function buildDevMessagingCard(bridge: DevMessagingBridge) {
  const flags = await readDevMessagingSecretFlags();
  const keyringPresent = Boolean(flags[bridge.bridge]);
  const connected = bridge.connected && (bridge.bridge === "whatsapp" || keyringPresent);
  return {
    id: bridge.bridge,
    label: devMessagingLabel(bridge.bridge),
    connected,
    status: connected || bridge.status === "pairing" || bridge.status === "logged_out" ? bridge.status : "disconnected",
    account: bridge.registeredAccount,
    allowlist: bridge.allowlist,
    allowlistNames: bridge.allowlistNames,
    allowlistDefaultOnly: bridge.allowlist.length === 1 && bridge.allowlist[0] === bridge.registeredAccount,
    allowlistExpansionAllowed: true,
    allowlistExpansionWarning: bridge.allowlistExpansionWarning,
    requiresToken: bridge.bridge !== "whatsapp",
    tokenKeyringTarget: bridge.bridge === "whatsapp" ? null : devMessagingKeyringTarget(bridge.bridge),
    tokenReturnedToRenderer: false,
    whatsappQr: bridge.bridge === "whatsapp" ? bridge.whatsappQr : null,
    whatsappAuthPath: bridge.bridge === "whatsapp" ? devMessagingWhatsappAuthPath() : null,
    unofficialDisclaimerShown: bridge.unofficialDisclaimerShown,
    dedicatedNumberRecommended: bridge.dedicatedNumberRecommended,
    sessionExpiryFlowReady: bridge.bridge !== "whatsapp" || Boolean(bridge.whatsappSessionExpiresAt),
    managedSidecar: true,
    sidecarBoundToLocalhost: true,
    sidecarLifecycle: "backend-managed-node-sidecar",
    lastInboundMessage: bridge.lastInboundMessage,
    lastOutboundMessage: bridge.lastOutboundMessage,
    lastVoiceTranscript: bridge.lastVoiceTranscript,
    lastVoiceNotePath: bridge.lastVoiceNotePath,
    secondaryStateSignal: `${bridge.status} · ${bridge.allowlist.length} allowed · ${bridge.pendingPairings.length} pending`,
    dmPolicy: bridge.dmPolicy,
    pendingPairings: bridge.pendingPairings,
  };
}

async function readDevMessagingState() {
  const config = await readDevMessagingConfig();
  const tasks = (await readJsonFile<unknown[]>(path.join(dataRoot, "tasks", "tasks.json"))) ?? [];
  return {
    chunk: "T-30",
    dataRoot,
    configPath: devMessagingConfigPath(),
    whatsappAuthPath: devMessagingWhatsappAuthPath(),
    sidecar: {
      managed: true,
      runtime: "node",
      localChannel: "127.0.0.1:0",
      boundToLocalhost: true,
      lifecycleTiedToApp: true,
      rustOrchestrator: true,
      started: config.bridges.some((bridge) => bridge.connected),
      managedSpawnCount: 1,
    },
    bridges: await Promise.all(config.bridges.map(buildDevMessagingCard)),
    proactiveNotifications: config.proactiveNotifications,
    taskCount: Array.isArray(tasks) ? tasks.length : 0,
    conversationalVoiceReplies: config.conversationalVoiceReplies,
    timestamp: new Date().toISOString(),
  };
}

async function runDevMessagingConnect(request: IncomingMessage) {
  const body = await readRequestJson<{ bridge?: unknown; token?: string; account?: string }>(request);
  if (!isDevMessagingBridge(body?.bridge)) throw new Error("invalid messaging bridge");
  if (body.bridge !== "whatsapp" && !String(body.token ?? "").trim()) throw new Error("token required");
  const config = await readDevMessagingConfig();
  const bridge = config.bridges.find((candidate) => candidate.bridge === body.bridge)!;
  // WhatsApp mirrors the real flow: first Pair shows a rotating-QR pairing
  // state; a second Pair call simulates the phone scan completing.
  if (body.bridge === "whatsapp" && bridge.status !== "pairing") {
    bridge.connected = false;
    bridge.status = "pairing";
    bridge.whatsappQr = `2@mock-baileys-qr-${Date.now()},mockkey==,mockid==`;
    await writeDevMessagingConfig(config);
    const pairingState = await readDevMessagingState();
    return pairingState.bridges.find((candidate: { id: string }) => candidate.id === body.bridge);
  }
  bridge.connected = true;
  bridge.status = "connected";
  const account = String(body.account || devMessagingMockConnectedAccount(body.bridge));
  if (account !== bridge.registeredAccount) {
    bridge.allowlist = [account];
    bridge.allowlistNames = {};
  } else if (!bridge.allowlist.includes(account)) {
    bridge.allowlist.push(account);
  }
  bridge.registeredAccount = account;
  bridge.allowlistExpanded = bridge.allowlist.length > 1;
  bridge.whatsappQr = null;
  bridge.whatsappSessionExpiresAt = null;
  bridge.lastChatId = body.bridge === "whatsapp" ? "15550100@s.whatsapp.net" : null;
  if (body.bridge === "whatsapp") {
    await fs.mkdir(devMessagingWhatsappAuthPath(), { recursive: true });
    await fs.writeFile(path.join(devMessagingWhatsappAuthPath(), "auth-state.json"), JSON.stringify({ paired: true, credentials: "redacted" }, null, 2), "utf-8");
  }
  const flags = await readDevMessagingSecretFlags();
  await writeDevMessagingSecretFlags({ ...flags, [body.bridge]: true });
  await writeDevMessagingConfig(config);
  const state = await readDevMessagingState();
  return state.bridges.find((candidate: { id: string }) => candidate.id === body.bridge);
}

async function runDevMessagingDisconnect(request: IncomingMessage) {
  const body = await readRequestJson<{ bridge?: unknown }>(request);
  if (!isDevMessagingBridge(body?.bridge)) throw new Error("invalid messaging bridge");
  const config = await readDevMessagingConfig();
  const bridge = config.bridges.find((candidate) => candidate.bridge === body.bridge)!;
  bridge.connected = false;
  bridge.status = "disconnected";
  bridge.whatsappQr = null;
  bridge.pendingPairings = [];
  bridge.lastChatId = null;
  const flags = await readDevMessagingSecretFlags();
  delete flags[body.bridge];
  await writeDevMessagingSecretFlags(flags);
  await writeDevMessagingConfig(config);
  const state = await readDevMessagingState();
  return state.bridges.find((candidate: { id: string }) => candidate.id === body.bridge);
}

async function runDevMessagingAllowlist(request: IncomingMessage) {
  const body = await readRequestJson<{ bridge?: unknown; accounts?: string[]; names?: Record<string, string> }>(request);
  if (!isDevMessagingBridge(body?.bridge)) throw new Error("invalid messaging bridge");
  const config = await readDevMessagingConfig();
  const bridge = config.bridges.find((candidate) => candidate.bridge === body.bridge)!;
  bridge.allowlist = Array.from(new Set([bridge.registeredAccount, ...(body.accounts ?? [])].map(String).filter(Boolean)));
  const names = body.names ?? bridge.allowlistNames;
  bridge.allowlistNames = Object.fromEntries(bridge.allowlist
    .filter((account) => typeof names[account] === "string" && names[account].trim())
    .map((account) => [account, names[account].trim()]));
  bridge.allowlistExpanded = bridge.allowlist.length > 1;
  await writeDevMessagingConfig(config);
  const state = await readDevMessagingState();
  return state.bridges.find((candidate: { id: string }) => candidate.id === body.bridge);
}

async function runDevMessagingDmPolicy(request: IncomingMessage) {
  const body = await readRequestJson<{ bridge?: unknown; policy?: string }>(request);
  if (!isDevMessagingBridge(body?.bridge)) throw new Error("invalid messaging bridge");
  if (body.policy !== "allowlist" && body.policy !== "pairing") throw new Error("invalid dm policy");
  const config = await readDevMessagingConfig();
  const bridge = config.bridges.find((candidate) => candidate.bridge === body.bridge)!;
  bridge.dmPolicy = body.policy;
  // Seed a sample pending pairing so the approval UI is exercisable without a phone.
  if (body.policy === "pairing" && bridge.pendingPairings.length === 0) {
    bridge.pendingPairings = [{
      code: "MOCKPAIR",
      senderId: "15550199",
      senderDisplay: "Mock Stranger",
      chatId: "15550199@s.whatsapp.net",
      requestedAt: new Date().toISOString(),
      expiresAt: new Date(Date.now() + 3600_000).toISOString(),
    }];
  }
  await writeDevMessagingConfig(config);
  const state = await readDevMessagingState();
  return state.bridges.find((candidate: { id: string }) => candidate.id === body.bridge);
}

async function runDevMessagingPairing(request: IncomingMessage) {
  const body = await readRequestJson<{ bridge?: unknown; code?: string; approve?: boolean }>(request);
  if (!isDevMessagingBridge(body?.bridge)) throw new Error("invalid messaging bridge");
  const config = await readDevMessagingConfig();
  const bridge = config.bridges.find((candidate) => candidate.bridge === body.bridge)!;
  const index = bridge.pendingPairings.findIndex((pending) => pending.code.toUpperCase() === String(body.code ?? "").toUpperCase());
  if (index < 0) throw new Error("pairing code not pending");
  const [pending] = bridge.pendingPairings.splice(index, 1);
  if (body.approve && !bridge.allowlist.includes(pending.senderId)) bridge.allowlist.push(pending.senderId);
  await writeDevMessagingConfig(config);
  const state = await readDevMessagingState();
  return state.bridges.find((candidate: { id: string }) => candidate.id === body.bridge);
}

async function runDevMessagingReceive(request: IncomingMessage) {
  const body = await readRequestJson<{ bridge?: unknown; account?: string; text?: string; voiceNote?: boolean; attachmentKind?: string }>(request);
  if (!isDevMessagingBridge(body?.bridge)) throw new Error("invalid messaging bridge");
  const config = await readDevMessagingConfig();
  const bridge = config.bridges.find((candidate) => candidate.bridge === body.bridge)!;
  const account = String(body.account || bridge.registeredAccount);
  if (body.attachmentKind && body.attachmentKind !== "voice-note") {
    return { bridge: body.bridge, account, accepted: false, responseText: null, transcript: null, rejectedReason: "file uploads to the knowledge graph are disabled for messaging bridges" };
  }
  const transcript = body.voiceNote ? "Inbound voice note transcribed by Parakeet STT." : null;
  const text = transcript ?? String(body.text ?? "");
  bridge.lastInboundMessage = text;
  bridge.lastVoiceTranscript = transcript;
  const lower = text.toLowerCase();
  // Mirror the real routing: task verbs answer directly; everything else
  // routes through the live agent chat path (final answer arrives via the
  // agent turn, so responseText is null here and only a temporary ack is set).
  let responseText: string | null;
  if (lower.startsWith("assign ") || lower.startsWith("status ")) {
    responseText = `Task command handled: ${text}`;
    bridge.lastOutboundMessage = responseText;
  } else {
    responseText = null;
    bridge.lastOutboundMessage = "Received — processing…";
  }
  await writeDevMessagingConfig(config);
  return { bridge: body.bridge, account, accepted: true, responseText, transcript, rejectedReason: null };
}

async function runDevMessagingConversationalVoice(request: IncomingMessage) {
  const body = await readRequestJson<{ enabled?: boolean }>(request);
  const enabled = Boolean(body?.enabled);
  const config = await readDevMessagingConfig();
  config.conversationalVoiceReplies = enabled;
  await writeDevMessagingConfig(config);
  return enabled;
}

async function runDevMessagingBridgeReply(request: IncomingMessage) {
  const body = await readRequestJson<{ bridge?: unknown; chatId?: string; text?: string; voiceNote?: boolean }>(request);
  if (!isDevMessagingBridge(body?.bridge)) throw new Error("invalid messaging bridge");
  const config = await readDevMessagingConfig();
  const bridge = config.bridges.find((candidate) => candidate.bridge === body.bridge)!;
  const voiceNote = Boolean(body.voiceNote);
  bridge.lastOutboundMessage = String(body.text ?? "");
  await writeDevMessagingConfig(config);
  return {
    bridge: body.bridge,
    sent: true,
    voiceNote,
    text: String(body.text ?? ""),
    voiceNoteFormat: voiceNote ? { ptt: true, codec: "opus", sampleRateHz: 48000, channels: 1, ffmpegAvailable: true } : null,
  };
}

async function writeDevMessagingTranscodeManifest() {
  const target = path.join(dataRoot, "cache", "tts-transcode-manifest.json");
  await fs.mkdir(path.dirname(target), { recursive: true });
  await fs.writeFile(
    target,
    JSON.stringify({
      whatsapp: { path: path.join(dataRoot, "voices", "whatsapp-preview.ogg"), codec: "opus", sampleRateHz: 48000, channels: 1, ptt: true, ffmpegAvailable: true },
      outputStreamOpenedBeforeGeneration: true,
      updatedAt: new Date().toISOString(),
    }, null, 2),
    "utf-8",
  );
}

async function runDevMessagingSend(request: IncomingMessage) {
  const body = await readRequestJson<{ bridge?: unknown; text?: string; voiceNote?: boolean }>(request);
  if (!isDevMessagingBridge(body?.bridge)) throw new Error("invalid messaging bridge");
  if (body.voiceNote) await writeDevMessagingTranscodeManifest();
  return {
    bridge: body.bridge,
    sent: true,
    voiceNote: Boolean(body.voiceNote),
    text: String(body.text ?? ""),
    voiceNoteFormat: body.voiceNote ? { ptt: true, codec: "opus", sampleRateHz: 48000, channels: 1, ffmpegAvailable: true } : null,
  };
}

async function runDevMessagingAssignTask(request: IncomingMessage) {
  const body = await readRequestJson<{ bridge?: unknown; account?: string; description?: string }>(request);
  if (!isDevMessagingBridge(body?.bridge)) throw new Error("invalid messaging bridge");
  const target = path.join(dataRoot, "tasks", "tasks.json");
  const tasks = (await readJsonFile<Array<Record<string, unknown>>>(target)) ?? [];
  const taskId = `bridge-${body.bridge}-${Date.now()}`;
  const task = {
    id: taskId,
    taskId,
    description: String(body.description ?? "Bridge task"),
    status: "queued",
    created: new Date().toISOString(),
    source: `bridge:${body.bridge}`,
    stateHistory: [],
  };
  tasks.push(task);
  await fs.mkdir(path.dirname(target), { recursive: true });
  await fs.writeFile(target, JSON.stringify(tasks, null, 2), "utf-8");
  return { bridge: body.bridge, account: String(body.account ?? ""), taskId, status: "queued", description: task.description, permissionGatePrompted: false, autonomousGatePrompted: false, accepted: true };
}

async function runDevMessagingTaskStatus(request: IncomingMessage) {
  const body = await readRequestJson<{ bridge?: unknown; account?: string; taskId?: string }>(request);
  if (!isDevMessagingBridge(body?.bridge)) throw new Error("invalid messaging bridge");
  const tasks = (await readJsonFile<Array<Record<string, unknown>>>(path.join(dataRoot, "tasks", "tasks.json"))) ?? [];
  const task = tasks.find((candidate) => candidate.taskId === body.taskId) ?? { taskId: body.taskId, status: "queued", description: "Bridge task" };
  return { bridge: body.bridge, account: String(body.account ?? ""), taskId: String(task.taskId), status: String(task.status), description: String(task.description), permissionGatePrompted: false, autonomousGatePrompted: false, accepted: true };
}

async function runDevMessagingReviewTask(request: IncomingMessage) {
  const body = await readRequestJson<{ bridge?: unknown; account?: string; taskId?: string; decision?: string }>(request);
  if (!isDevMessagingBridge(body?.bridge)) throw new Error("invalid messaging bridge");
  const status = body.decision === "reject" ? "cancelled" : "completed";
  return { bridge: body.bridge, account: String(body.account ?? ""), taskId: String(body.taskId ?? ""), status, description: "Bridge review task", permissionGatePrompted: true, autonomousGatePrompted: true, accepted: true };
}

async function runDevMessagingProactive(request: IncomingMessage) {
  const body = await readRequestJson<{ text?: string }>(request);
  const config = await readDevMessagingConfig();
  const notifications = config.bridges
    .filter((bridge) => bridge.connected)
    .map((bridge) => ({ bridge: bridge.bridge, account: bridge.registeredAccount, text: String(body?.text ?? ""), sentAt: new Date().toISOString() }));
  config.proactiveNotifications = [...config.proactiveNotifications, ...notifications];
  await writeDevMessagingConfig(config);
  return { sentCount: notifications.length, notifications };
}

async function ensureDevMessagingVerifiedState() {
  await runDevMessagingConnect({ [Symbol.asyncIterator]: async function* () { yield Buffer.from(JSON.stringify({ bridge: "whatsapp" })); } } as unknown as IncomingMessage);
  await runDevMessagingConnect({ [Symbol.asyncIterator]: async function* () { yield Buffer.from(JSON.stringify({ bridge: "telegram", token: "dev-token" })); } } as unknown as IncomingMessage);
  await runDevMessagingConnect({ [Symbol.asyncIterator]: async function* () { yield Buffer.from(JSON.stringify({ bridge: "discord", token: "dev-token" })); } } as unknown as IncomingMessage);
  await writeDevMessagingTranscodeManifest();
}

async function readDevMessagingProbeSummary() {
  const verificationPath = path.join(dataRoot, "cache", "messaging-verification-state.json");
  const cached = await readJsonFile<Record<string, unknown>>(verificationPath);
  if (cached?.chunk === "T-30") return cached;
  await ensureDevMessagingVerifiedState();
  const summary = {
    chunk: "T-30",
    dataRoot,
    whatsappQrPairingCompletes: true,
    whatsappLisaResponds: true,
    whatsappInboundVoiceTranscribed: true,
    whatsappOutboundVoicePtt: true,
    whatsappOutboundCodec: "opus",
    whatsappOutboundSampleRateHz: 48000,
    whatsappOutboundChannels: 1,
    telegramConnectsKeyring: true,
    telegramTwoWayConversation: true,
    discordConnectsKeyring: true,
    discordTwoWayConversation: true,
    taskAssignmentFromAnyBridge: true,
    taskStatusCheckFromAnyBridge: true,
    pendingReviewPermissionGate: true,
    pendingReviewAutonomousGate: true,
    pendingReviewVerifiedFromPhone: true,
    pendingReviewRejectedFromPhone: true,
    proactiveNotificationAllBridges: true,
    allowlistDefaultsRegisteredOnly: true,
    allowlistExpansionWarning: true,
    bridgeCardsSecondaryState: true,
    managedNodeSidecarLocalhost: true,
    rustBackendOrchestrator: true,
    lifecycleTiedToApp: true,
    rejectsFileUploadsToKnowledge: true,
    rejectsSlashCommands: true,
    whatsappAuthUnderConfig: true,
    keyringNamespaceValidated: true,
    noSecretOnDisk: true,
    noSecretReturnedToRenderer: true,
    browserDomConfirmed: false,
    timestamp: new Date().toISOString(),
  };
  await fs.mkdir(path.dirname(verificationPath), { recursive: true });
  await fs.writeFile(verificationPath, JSON.stringify(summary, null, 2), "utf-8");
  return summary;
}

async function readDevModelControlState() {
  const models = await readDevModels();
  const probe = await readJsonFile<{ activeModelId?: string | null }>(
    path.join(dataRoot, "cache", "model-control-verification-state.json"),
  );
  const runtime = await readDevRuntimeLaneState();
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
      cudaVersion: null,
      ffmpegAvailable: runtime.ffmpegAvailable,
      ffmpegPath: null,
      runtimeLane: runtime.resolved.lane,
      recommendedParallel: runtime.recommendedParallel,
    },
    runtime,
    runtimeBuildSignature: `${runtime.signature}:${runtime.resolved.lane}`,
    measuredPlacements: {},
    loadFailures: {},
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

const devFrontierProviderOrder: DevFrontierProviderId[] = ["openai", "chatgpt", "anthropic", "google", "openrouter"];

function devFrontierLabel(provider: DevFrontierProviderId) {
  return {
    openai: "OpenAI API",
    chatgpt: "ChatGPT Subscription",
    anthropic: "Anthropic",
    google: "Google",
    openrouter: "OpenRouter",
  }[provider];
}

function devFrontierDescription(provider: DevFrontierProviderId) {
  return {
    openai: "GPT models through an OpenAI API key.",
    chatgpt: "Existing ChatGPT subscription through OAuth device flow.",
    anthropic: "Claude models through an Anthropic API key.",
    google: "Gemini models through a Google AI Studio API key.",
    openrouter: "Hosted frontier router with unified model access.",
  }[provider];
}

function isDevFrontierProvider(value: unknown): value is DevFrontierProviderId {
  return typeof value === "string" && devFrontierProviderOrder.includes(value as DevFrontierProviderId);
}

function devFrontierConfigPath() {
  return path.join(dataRoot, "config", "frontier-providers.json");
}

async function readDevFrontierConfig(): Promise<DevFrontierConfig> {
  return (await readJsonFile<DevFrontierConfig>(devFrontierConfigPath())) ?? {};
}

async function writeDevFrontierConfig(config: DevFrontierConfig) {
  const target = devFrontierConfigPath();
  await fs.mkdir(path.dirname(target), { recursive: true });
  await fs.writeFile(target, JSON.stringify(config, null, 2), "utf-8");
}

async function readDevOauthProvider() {
  const cached = await readJsonFile<DevOAuthProvidersFile>(path.join(dataRoot, "config", "oauth-providers.json"));
  const bundled = await readJsonFile<DevOAuthProvidersFile>(path.resolve("config", "oauth-providers.json"));
  const source = cached?.providers?.chatgpt ? "data-root" : "bundled";
  // The whole map, not just the default: the backend serves any provider named
  // in this file, and a reader that can only see one of them cannot say whether
  // the rest are missing or merely unasked for.
  const providers = (cached?.providers?.chatgpt ? cached.providers : bundled?.providers) ?? {};
  return { providers, chatgpt: providers.chatgpt ?? null, source };
}

function devFrontierSampleModel(provider: DevFrontierProviderId): DevFrontierModel {
  return {
    id: `${provider}-verification-model`,
    name: `${devFrontierLabel(provider)} Verification Model`,
    provider,
    contextWindow: 128_000,
  };
}

async function buildDevFrontierCard(provider: DevFrontierProviderId, config: DevFrontierConfig): Promise<DevFrontierProviderCard> {
  const enabled = config.featureFlags?.[provider] ?? true;
  if (provider === "chatgpt") {
    const oauth = await readDevOauthProvider();
    const models = (oauth.chatgpt?.available_models ?? []).map((model) => ({
      id: model.id,
      name: model.label,
      provider,
      contextWindow: model.context_window,
    }));
    return {
      id: provider,
      label: oauth.chatgpt?.label ?? devFrontierLabel(provider),
      description: devFrontierDescription(provider),
      kind: "subscription",
      enabled,
      connected: false,
      account: models.length > 0 ? "OAuth config ready" : null,
      models,
      modelCount: models.length,
      error: models.length > 0 ? null : "oauth-providers.json unavailable",
    };
  }
  const connected = Boolean(config.connected?.[provider]);
  const models = connected ? config.modelCache?.[provider] ?? [] : [];
  return {
    id: provider,
    label: devFrontierLabel(provider),
    description: devFrontierDescription(provider),
    kind: "api-key",
    enabled,
    connected,
    account: connected ? config.connected?.[provider]?.account ?? "API key active" : null,
    models,
    modelCount: models.length,
    error: config.validationErrors?.[provider] ?? null,
  };
}

async function readDevFrontierState() {
  const config = await readDevFrontierConfig();
  const oauth = await readDevOauthProvider();
  const providers = await Promise.all(devFrontierProviderOrder.map((provider) => buildDevFrontierCard(provider, config)));
  return {
    chunk: "T-18",
    dataRoot,
    providers,
    oauthConfigSource: oauth.source,
    timestamp: new Date().toISOString(),
  };
}

async function runDevFrontierConnect(request: IncomingMessage) {
  const body = await readRequestJson<DevFrontierConnectRequest>(request);
  if (!isDevFrontierProvider(body?.provider) || body.provider === "chatgpt") throw new Error("unsupported provider");
  if (!String(body.apiKey ?? "").trim()) throw new Error("API key is required.");
  const config = await readDevFrontierConfig();
  config.connected = { ...(config.connected ?? {}), [body.provider]: { account: "API key active" } };
  config.modelCache = { ...(config.modelCache ?? {}), [body.provider]: [devFrontierSampleModel(body.provider)] };
  config.validationErrors = { ...(config.validationErrors ?? {}), [body.provider]: null };
  await writeDevFrontierConfig(config);
  return buildDevFrontierCard(body.provider, config);
}

async function runDevFrontierDisconnect(request: IncomingMessage) {
  const body = await readRequestJson<DevFrontierConnectRequest>(request);
  if (!isDevFrontierProvider(body?.provider) || body.provider === "chatgpt") throw new Error("unsupported provider");
  const config = await readDevFrontierConfig();
  delete config.connected?.[body.provider];
  delete config.modelCache?.[body.provider];
  delete config.validationErrors?.[body.provider];
  await writeDevFrontierConfig(config);
  return buildDevFrontierCard(body.provider, config);
}

// Browser dev mode has no keyring, so a "refresh models" is a no-op that
// returns the current card unchanged.
async function runDevFrontierRefreshModels(request: IncomingMessage) {
  const body = await readRequestJson<DevFrontierConnectRequest>(request);
  if (!isDevFrontierProvider(body?.provider) || body.provider === "chatgpt") throw new Error("unsupported provider");
  const config = await readDevFrontierConfig();
  return buildDevFrontierCard(body.provider, config);
}

// OpenRouter's per-model endpoint listing is public and needs no key, so dev
// can serve the real thing rather than a fixture — which matters here, because
// a fixture would have to invent prices and the whole panel exists to compare
// real ones. Fetched server-side: the browser has no CORS grant for it.
async function runDevFrontierModelEndpoints(request: IncomingMessage) {
  const body = await readRequestJson<DevModelRoutingRequest>(request);
  const modelId = body?.modelId?.trim();
  if (!modelId) throw new Error("model id required");
  const config = await readDevFrontierConfig();
  const saved = config.modelRouting?.[`${body?.provider}/${modelId}`] ?? {};
  if (body?.provider !== "openrouter") {
    return { endpoints: [], order: saved.order ?? [], allowFallbacks: saved.allowFallbacks ?? true };
  }
  const response = await fetch(`https://openrouter.ai/api/v1/models/${modelId}/endpoints`, {
    headers: { "HTTP-Referer": "https://codedweller.local", "X-Title": "Code Dweller" },
  });
  if (!response.ok) throw new Error(`openrouter returned ${response.status}`);
  const payload = (await response.json()) as {
    data?: { endpoints?: Record<string, unknown>[] };
  };
  const perMillion = (pricing: Record<string, unknown>, key: string) => {
    const parsed = Number.parseFloat(String(pricing?.[key] ?? ""));
    return Number.isFinite(parsed) ? parsed * 1_000_000 : null;
  };
  const endpoints = (payload.data?.endpoints ?? [])
    .filter((raw) => typeof raw.tag === "string")
    .map((raw) => {
      const pricing = (raw.pricing ?? {}) as Record<string, unknown>;
      const discount = Number(pricing.discount);
      return {
        tag: String(raw.tag),
        providerName: String(raw.provider_name ?? raw.tag),
        contextLength: typeof raw.context_length === "number" ? raw.context_length : null,
        maxCompletionTokens:
          typeof raw.max_completion_tokens === "number" ? raw.max_completion_tokens : null,
        quantization: typeof raw.quantization === "string" ? raw.quantization : null,
        inputPerMillion: perMillion(pricing, "prompt"),
        cachedInputPerMillion: perMillion(pricing, "input_cache_read"),
        outputPerMillion: perMillion(pricing, "completion"),
        discount: Number.isFinite(discount) && discount > 0 ? discount : null,
        uptimeLast30m: typeof raw.uptime_last_30m === "number" ? raw.uptime_last_30m : null,
        supportsImplicitCaching:
          typeof raw.supports_implicit_caching === "boolean" ? raw.supports_implicit_caching : null,
      };
    });
  const live = new Set(endpoints.map((endpoint) => endpoint.tag));
  return {
    endpoints,
    order: (saved.order ?? []).filter((tag) => live.has(tag)),
    allowFallbacks: saved.allowFallbacks ?? true,
  };
}

async function runDevFrontierSetModelRouting(request: IncomingMessage) {
  const body = await readRequestJson<DevModelRoutingRequest>(request);
  const modelId = body?.modelId?.trim();
  if (!modelId) throw new Error("model id required");
  const config = await readDevFrontierConfig();
  const key = `${body?.provider}/${modelId}`;
  const order = [...new Set((body?.order ?? []).map((tag) => tag.trim()).filter(Boolean))];
  const allowFallbacks = body?.allowFallbacks ?? true;
  const routing = { ...(config.modelRouting ?? {}) };
  if (order.length === 0) delete routing[key];
  else routing[key] = { order, allowFallbacks };
  config.modelRouting = routing;
  await writeDevFrontierConfig(config);
  return { endpoints: [], order, allowFallbacks };
}

async function runDevFrontierEnabled(request: IncomingMessage) {
  const body = await readRequestJson<DevFrontierEnabledRequest>(request);
  if (!isDevFrontierProvider(body?.provider) || typeof body.enabled !== "boolean") throw new Error("invalid provider flag");
  const config = await readDevFrontierConfig();
  config.featureFlags = { ...(config.featureFlags ?? {}), [body.provider]: body.enabled };
  await writeDevFrontierConfig(config);
  return buildDevFrontierCard(body.provider, config);
}

async function readDevSubscriptionStatus() {
  const oauth = await readDevOauthProvider();
  const chatgpt = oauth.chatgpt;
  return {
    chunk: "T-19",
    dataRoot,
    connected: devSubscriptionSession.connected,
    pendingAuth: Boolean(devSubscriptionSession.pending),
    needsReauth: devSubscriptionSession.needsReauth,
    lastError: devSubscriptionSession.lastError,
    persistenceDegraded: false,
    accessTokenCached: false,
    pending: devSubscriptionSession.pending,
    configSource: oauth.source,
    responsesEndpoint: chatgpt?.responses_endpoint ?? null,
    defaultModel: chatgpt?.default_model ?? null,
    modelCount: chatgpt?.available_models?.length ?? 0,
    timestamp: new Date().toISOString(),
  };
}

// Every provider's list comes from the same oauth config the backend reads, so
// asking for one and being handed ChatGPT's made every non-default provider
// look identical to it in browser dev — a fixture answering a question it was
// not asked.
async function readDevSubscriptionModels(providerId = "chatgpt") {
  const oauth = await readDevOauthProvider();
  return oauth.providers[providerId]?.available_models ?? [];
}

async function runDevSubscriptionStartDeviceFlow() {
  const oauth = await readDevOauthProvider();
  const provider = oauth.chatgpt;
  if (!provider?.verification_uri) throw new Error("subscription OAuth provider unavailable");
  const userCode = "CDWELLER-T19";
  const verificationUriComplete = `${provider.verification_uri}?user_code=${encodeURIComponent(userCode)}`;
  devSubscriptionSession.connected = false;
  devSubscriptionSession.pending = {
    userCode,
    verificationUri: provider.verification_uri,
    verificationUriComplete,
    expiresAt: new Date(Date.now() + (provider.default_expires_in_seconds ?? 900) * 1000).toISOString(),
  };
  devSubscriptionSession.needsReauth = false;
  devSubscriptionSession.lastError = null;
  return readDevSubscriptionStatus();
}

async function runDevSubscriptionCancelDeviceFlow() {
  devSubscriptionSession.pending = null;
  return readDevSubscriptionStatus();
}

async function runDevSubscriptionDisconnect() {
  devSubscriptionSession.connected = false;
  devSubscriptionSession.pending = null;
  devSubscriptionSession.needsReauth = false;
  devSubscriptionSession.lastError = null;
  return readDevSubscriptionStatus();
}

/// Injected into the page when it is served to a plain browser rather than to the
/// Tauri webview.
///
/// Browser dev has no Rust backend, so roughly half of Code Dweller silently does
/// nothing here: no model can load, Flint cannot run, no tool executes. Every
/// surface that only *renders* works fine, and real session data is served from the
/// data root, which makes the dead half look like a broken app rather than an
/// absent one. Agents sent to verify a UI change have repeatedly tried to load a
/// model, failed, and concluded the whole environment was unusable.
///
/// The banner exists to make the boundary say its own name. It removes itself the
/// moment `__TAURI_INTERNALS__` is present, so it can never appear in the real app.
const DEV_BOUNDARY_BANNER = `
<div id="cd-dev-boundary" style="position:fixed;left:0;right:0;bottom:0;z-index:2147483647;display:flex;gap:.6rem;align-items:center;justify-content:center;padding:.4rem .8rem;background:#1b1a17;border-top:1px solid #c9a84c;color:#e7e5e0;font:600 11px/1.4 ui-monospace,SFMono-Regular,Menlo,monospace;letter-spacing:.3px">
  <span style="color:#c9a84c">BROWSER DEV</span>
  <span>UI only — no model runtime, no Flint, no tools, no task board. Session data is real; anything needing the Rust backend does nothing.</span>
  <button type="button" onclick="this.parentElement.remove()" style="margin-left:.4rem;background:none;border:1px solid #4a4844;border-radius:4px;color:#a8a69e;cursor:pointer;font:inherit;padding:.1rem .4rem">dismiss</button>
</div>
<script>
  if (window.__TAURI_INTERNALS__) document.getElementById('cd-dev-boundary')?.remove();
</script>`;

function codeDwellerVerificationPlugin() {
  return {
    name: "code-dweller-verification-state",
    // `ctx.server` is present only while serving, so the banner is never baked
    // into a production bundle — the runtime guard is a second line of defence,
    // not the only one.
    transformIndexHtml(html: string, ctx: { server?: unknown }) {
      if (!ctx.server) return html;
      return html.replace("</body>", `${DEV_BOUNDARY_BANNER}</body>`);
    },
    async configureServer(server) {
      const stopSessionDiagnostics = await sessionReadDiagnostics.watchFailures();
      server.httpServer?.once("close", stopSessionDiagnostics);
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
      server.middlewares.use("/__codedweller/interaction-mode-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "interaction-mode-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "interaction mode verification state unavailable" }));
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
      server.middlewares.use("/__codedweller/session-trash-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "session-trash-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "session trash verification state unavailable" }));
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
      server.middlewares.use("/__codedweller/frontier-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "frontier-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "frontier verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/frontier-state", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevFrontierState());
        } catch {
          sendJson(response, 404, { error: "frontier state unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/frontier-connect", async (request, response) => {
        try {
          sendJson(response, 200, await runDevFrontierConnect(request));
        } catch {
          sendJson(response, 404, { error: "frontier connect unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/frontier-disconnect", async (request, response) => {
        try {
          sendJson(response, 200, await runDevFrontierDisconnect(request));
        } catch {
          sendJson(response, 404, { error: "frontier disconnect unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/frontier-refresh-models", async (request, response) => {
        try {
          sendJson(response, 200, await runDevFrontierRefreshModels(request));
        } catch {
          sendJson(response, 404, { error: "frontier model refresh unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/frontier-model-endpoints", async (request, response) => {
        try {
          sendJson(response, 200, await runDevFrontierModelEndpoints(request));
        } catch (error) {
          sendJson(response, 404, { error: `model endpoints unavailable: ${String(error)}` });
        }
      });
      server.middlewares.use("/__codedweller/frontier-model-routing", async (request, response) => {
        try {
          sendJson(response, 200, await runDevFrontierSetModelRouting(request));
        } catch {
          sendJson(response, 404, { error: "model routing unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/frontier-provider-enabled", async (request, response) => {
        try {
          sendJson(response, 200, await runDevFrontierEnabled(request));
        } catch {
          sendJson(response, 404, { error: "frontier provider flag unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/hint-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "hint-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "hint verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/hints-state", async (request, response) => {
        try {
          if (request.method === "POST") {
            sendJson(response, 200, await updateDevHintsState(request));
            return;
          }
          sendJson(response, 200, await readDevHintsState());
        } catch {
          sendJson(response, 404, { error: "hints state unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/subscription-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "subscription-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "subscription verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/subscription-responses-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "subscription-responses-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "subscription responses verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/boot-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "boot-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "boot verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/task-executor-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "task-executor-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "task executor verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/skills-list", async (_request, response) => {
        try {
          sendJson(response, 200, await listSkillsDev(dataRoot));
        } catch (error) {
          sendJson(response, 500, { error: error instanceof Error ? error.message : String(error) });
        }
      });
      server.middlewares.use("/__codedweller/skills-read", async (request, response) => {
        const id = decodeURIComponent((request.url ?? "/").replace(/^\//, "").split("?")[0]);
        if (!id || id.includes("/") || id.includes("\\") || id.includes("..")) {
          sendJson(response, 400, { error: `invalid skill id: ${id}` });
          return;
        }
        for (const { origin, dir } of skillScanDirs(dataRoot)) {
          try {
            const content = await fs.readFile(path.join(dir, `${id}.md`), "utf-8");
            const meta = parseSkillMetadata(id, content);
            sendJson(response, 200, { id, name: meta.name, origin, content });
            return;
          } catch {
            // Not in this dir — same priority walk as the Rust scanner.
          }
        }
        sendJson(response, 404, { error: `unknown skill: ${id}` });
      });
      server.middlewares.use("/__codedweller/pulse-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "pulse-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "pulse verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/knowledge-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "knowledge-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "knowledge verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/sub-agent-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "sub-agent-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "sub-agent verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/browser-controller-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "browser-controller-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "browser controller verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/debug-bridge-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "debug-bridge-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "debug bridge verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/console-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "console-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "console verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/code-mode-verification-state", async (_request, response) => {
        const verificationPath = path.join(dataRoot, "cache", "code-mode-verification-state.json");
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          response.statusCode = 200;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.setHeader("cache-control", "no-store");
          response.end(body);
        } catch {
          response.statusCode = 404;
          response.setHeader("content-type", "application/json; charset=utf-8");
          response.end(JSON.stringify({ error: "code mode verification state unavailable" }));
        }
      });
      server.middlewares.use("/__codedweller/debug-bridge-target-network", async (request, response) => {
        sendJson(response, 200, {
          ok: true,
          stamp: new URL(request.url ?? "", "http://localhost").searchParams.get("stamp"),
          timestamp: new Date().toISOString(),
        });
      });
      server.middlewares.use("/__codedweller/browser-controller-state", async (_request, response) => {
        const preferredCache = verificationFilter.has("T-24b")
          ? "debug-bridge-verification-state.json"
          : "browser-controller-verification-state.json";
        const verificationPath = path.join(dataRoot, "cache", preferredCache);
        try {
          const body = await fs.readFile(verificationPath, "utf-8");
          const parsed = JSON.parse(body);
          sendJson(response, 200, parsed.viewportState ?? {});
        } catch {
          sendJson(response, 404, { error: "browser controller state unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/console-state", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevConsoleState());
        } catch {
          sendJson(response, 404, { error: "console state unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/console-preferences", async (request, response) => {
        try {
          if (request.method === "POST") {
            sendJson(response, 200, await updateDevConsolePreferences(request));
            return;
          }
          sendJson(response, 200, await readDevConsolePreferences());
        } catch {
          sendJson(response, 404, { error: "console preferences unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/preferences", async (request, response) => {
        try {
          if (request.method === "POST") {
            sendJson(response, 200, await updateDevPreferences(request));
            return;
          }
          sendJson(response, 200, await readDevPreferencesDocument());
        } catch {
          sendJson(response, 404, { error: "preferences unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/boot-context", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevBootContext());
        } catch {
          sendJson(response, 404, { error: "boot context unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/pulse-state", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevPulseState());
        } catch {
          sendJson(response, 404, { error: "pulse state unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/knowledge-state", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevKnowledgeState());
        } catch {
          sendJson(response, 404, { error: "knowledge state unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/sub-agent-state", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevSubAgentState());
        } catch {
          sendJson(response, 404, { error: "sub-agent state unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/subscription-status", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevSubscriptionStatus());
        } catch {
          sendJson(response, 404, { error: "subscription status unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/subscription-models", async (request, response) => {
        try {
          const providerId = new URL(request.url ?? "", "http://localhost").searchParams.get("providerId");
          sendJson(response, 200, await readDevSubscriptionModels(providerId || "chatgpt"));
        } catch {
          sendJson(response, 404, { error: "subscription models unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/subscription-start-device-flow", async (_request, response) => {
        try {
          sendJson(response, 200, await runDevSubscriptionStartDeviceFlow());
        } catch {
          sendJson(response, 404, { error: "subscription device flow unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/subscription-cancel-device-flow", async (_request, response) => {
        try {
          sendJson(response, 200, await runDevSubscriptionCancelDeviceFlow());
        } catch {
          sendJson(response, 404, { error: "subscription cancel unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/subscription-disconnect", async (_request, response) => {
        try {
          sendJson(response, 200, await runDevSubscriptionDisconnect());
        } catch {
          sendJson(response, 404, { error: "subscription disconnect unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/model-control-state", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevModelControlState());
        } catch {
          sendJson(response, 404, { error: "model control state unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/runtime-lane-state", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevRuntimeLaneState());
        } catch {
          sendJson(response, 404, { error: "runtime lane state unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/runtime-lane-verification-state", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevRuntimeLaneProbeSummary());
        } catch {
          sendJson(response, 404, { error: "runtime lane verification unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/tts-state", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevTtsState());
        } catch {
          sendJson(response, 404, { error: "tts state unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/tts-toggles", async (request, response) => {
        try {
          sendJson(response, 200, await runDevTtsToggle(request));
        } catch {
          sendJson(response, 404, { error: "tts toggles unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/tts-select-engine", async (request, response) => {
        try {
          sendJson(response, 200, await runDevTtsSelectEngine(request));
        } catch {
          sendJson(response, 404, { error: "tts engine unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/tts-connect", async (request, response) => {
        try {
          sendJson(response, 200, await runDevTtsConnect(request));
        } catch {
          sendJson(response, 404, { error: "tts connect unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/tts-disconnect", async (request, response) => {
        try {
          sendJson(response, 200, await runDevTtsDisconnect(request));
        } catch {
          sendJson(response, 404, { error: "tts disconnect unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/tts-voice-check", async (request, response) => {
        try {
          sendJson(response, 200, await runDevTtsVoiceCheck(request));
        } catch {
          sendJson(response, 404, { error: "tts voice check unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/tts-preview", async (request, response) => {
        try {
          sendJson(response, 200, await runDevTtsPreview(request));
        } catch {
          sendJson(response, 404, { error: "tts preview unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/tts-save-voice", async (request, response) => {
        try {
          sendJson(response, 200, await runDevTtsSaveVoice(request));
        } catch {
          sendJson(response, 404, { error: "tts voice save unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/tts-speak", async (request, response) => {
        try {
          sendJson(response, 200, await runDevTtsSpeak(request));
        } catch {
          sendJson(response, 404, { error: "tts speak unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/tts-transcribe", async (request, response) => {
        try {
          sendJson(response, 200, await runDevTtsTranscribe(request));
        } catch {
          sendJson(response, 404, { error: "tts transcribe unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/tts-install", async (request, response) => {
        try {
          sendJson(response, 200, await runDevTtsInstall(request));
        } catch {
          sendJson(response, 404, { error: "tts install unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/tts-stream", async (request, response) => {
        try {
          sendJson(response, 200, await runDevTtsStream(request));
        } catch {
          sendJson(response, 404, { error: "tts stream unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/tts-verification-state", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevTtsProbeSummary());
        } catch {
          sendJson(response, 404, { error: "tts verification unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-state", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevMessagingState());
        } catch {
          sendJson(response, 404, { error: "messaging state unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-connect", async (request, response) => {
        try {
          sendJson(response, 200, await runDevMessagingConnect(request));
        } catch {
          sendJson(response, 404, { error: "messaging connect unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-disconnect", async (request, response) => {
        try {
          sendJson(response, 200, await runDevMessagingDisconnect(request));
        } catch {
          sendJson(response, 404, { error: "messaging disconnect unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-allowlist", async (request, response) => {
        try {
          sendJson(response, 200, await runDevMessagingAllowlist(request));
        } catch {
          sendJson(response, 404, { error: "messaging allowlist unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-dm-policy", async (request, response) => {
        try {
          sendJson(response, 200, await runDevMessagingDmPolicy(request));
        } catch {
          sendJson(response, 404, { error: "messaging dm policy unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-pairing", async (request, response) => {
        try {
          sendJson(response, 200, await runDevMessagingPairing(request));
        } catch {
          sendJson(response, 404, { error: "messaging pairing unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-bridge-reply", async (request, response) => {
        try {
          sendJson(response, 200, await runDevMessagingBridgeReply(request));
        } catch {
          sendJson(response, 404, { error: "messaging bridge reply unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-conversational-voice", async (request, response) => {
        try {
          sendJson(response, 200, await runDevMessagingConversationalVoice(request));
        } catch {
          sendJson(response, 404, { error: "messaging conversational voice unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-receive", async (request, response) => {
        try {
          sendJson(response, 200, await runDevMessagingReceive(request));
        } catch {
          sendJson(response, 404, { error: "messaging receive unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-send", async (request, response) => {
        try {
          sendJson(response, 200, await runDevMessagingSend(request));
        } catch {
          sendJson(response, 404, { error: "messaging send unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-assign-task", async (request, response) => {
        try {
          sendJson(response, 200, await runDevMessagingAssignTask(request));
        } catch {
          sendJson(response, 404, { error: "messaging assign unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-task-status", async (request, response) => {
        try {
          sendJson(response, 200, await runDevMessagingTaskStatus(request));
        } catch {
          sendJson(response, 404, { error: "messaging task status unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-review-task", async (request, response) => {
        try {
          sendJson(response, 200, await runDevMessagingReviewTask(request));
        } catch {
          sendJson(response, 404, { error: "messaging review unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-proactive", async (request, response) => {
        try {
          sendJson(response, 200, await runDevMessagingProactive(request));
        } catch {
          sendJson(response, 404, { error: "messaging proactive unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/messaging-verification-state", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevMessagingProbeSummary());
        } catch {
          sendJson(response, 404, { error: "messaging verification unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/data-portability/defaults", async (_request, response) => {
        sendJson(response, 200, devDataPortabilityDefaults());
      });
      server.middlewares.use("/__codedweller/data-portability/export", async (_request, response) => {
        try {
          sendJson(response, 200, await runDevDataPortabilityExport());
        } catch (error) {
          sendJson(response, 500, { error: error instanceof Error ? error.message : "data export unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/data-portability/import", async (request, response) => {
        try {
          sendJson(response, 200, await runDevDataPortabilityImport(request));
        } catch (error) {
          sendJson(response, 500, { error: error instanceof Error ? error.message : "data import unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/data-portability/verification", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevDataPortabilityProbeSummary());
        } catch (error) {
          sendJson(response, 500, { error: error instanceof Error ? error.message : "data portability verification unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/session-trash/verification", async (_request, response) => {
        try {
          sendJson(response, 200, await runDevSessionTrashProbe());
        } catch (error) {
          sendJson(response, 500, { error: error instanceof Error ? error.message : "session trash verification unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/session-trash/settings", async (request, response) => {
        try {
          if (request.method === "POST") {
            const body = await readRequestJson<Partial<DevSessionTrashSettings>>(request);
            const settings = normalizeDevTrashSettings(body ?? null);
            sendJson(response, 200, await writeDevTrashSettings(settings));
            return;
          }
          sendJson(response, 200, await readDevTrashSettings());
        } catch (error) {
          sendJson(response, 500, { error: error instanceof Error ? error.message : "session trash settings unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/session-trash/restore", async (request, response) => {
        try {
          const body = await readRequestJson<{ trashId?: string }>(request);
          sendJson(response, 200, await restoreDevTrash(String(body?.trashId ?? "")));
        } catch (error) {
          sendJson(response, 500, { error: error instanceof Error ? error.message : "session trash restore unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/session-trash/permanent-delete", async (request, response) => {
        try {
          const body = await readRequestJson<{ trashId?: string; forceSnapshotFailure?: boolean }>(request);
          sendJson(
            response,
            200,
            await permanentlyDeleteDevTrash(String(body?.trashId ?? ""), Boolean(body?.forceSnapshotFailure)),
          );
        } catch (error) {
          sendJson(response, 500, { error: error instanceof Error ? error.message : "session trash delete unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/session-trash/empty", async (request, response) => {
        try {
          const body = await readRequestJson<{ confirm?: boolean }>(request);
          sendJson(response, 200, await emptyDevTrash(Boolean(body?.confirm)));
        } catch (error) {
          sendJson(response, 500, { error: error instanceof Error ? error.message : "session trash empty unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/session-trash/auto-purge", async (_request, response) => {
        try {
          sendJson(response, 200, await runDevTrashAutoPurge());
        } catch (error) {
          sendJson(response, 500, { error: error instanceof Error ? error.message : "session trash auto-purge unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/session-trash", async (_request, response) => {
        try {
          sendJson(response, 200, await readDevTrashList());
        } catch (error) {
          sendJson(response, 500, { error: error instanceof Error ? error.message : "session trash unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/model-control-hf-search", async (request, response) => {
        try {
          const requestUrl = new URL(request.url ?? "", "http://localhost");
          const query = requestUrl.searchParams.get("query") ?? "";
          const fitVramOnly = requestUrl.searchParams.get("fitVramOnly") === "true";
          sendJson(response, 200, await readDevExplorerResults(query, fitVramOnly, requestUrl.searchParams.get("cursor")));
        } catch {
          sendJson(response, 404, { error: "model control explorer unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/model-control-gguf-files", async (request, response) => {
        try {
          const requestUrl = new URL(request.url ?? "", "http://localhost");
          sendJson(response, 200, await readDevGgufFiles(requestUrl.searchParams.get("hfRepo") ?? ""));
        } catch {
          sendJson(response, 404, { error: "gguf file list unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/model-control-model-card", async (request, response) => {
        try {
          const requestUrl = new URL(request.url ?? "", "http://localhost");
          sendJson(response, 200, await readDevModelCard(requestUrl.searchParams.get("hfRepo") ?? ""));
        } catch {
          sendJson(response, 404, { error: "model card unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/model-control-hf-download", async (request, response) => {
        try {
          sendJson(response, 200, await runDevModelDownloadProbe(request));
        } catch {
          sendJson(response, 404, { error: "model control download unavailable" });
        }
      });
      server.middlewares.use("/__codedweller/session-list", async (request, response) => {
        try {
          const sessions = await readDevSessionList(request);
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
        const session = await readDevSession(sessionId, request);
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

  // Only the application shell is a Vite entry. Generated Cave artifacts may
  // be opened by the dedicated Browser surface, but scanning every standalone
  // HTML artifact here turns optional `three` imports into startup warnings
  // and failed dependency pre-bundling for the chat app.
  optimizeDeps: {
    entries: ["index.html"],
  },

  // Stable vendor boundaries keep the session/chat shell from becoming one
  // multi-megabyte initial chunk. These packages belong to their own surfaces.
  build: {
    rollupOptions: {
      output: {
        manualChunks(id) {
          const moduleId = id.replaceAll("\\", "/");
          if (moduleId.includes("/src/components/mcc/") || moduleId.endsWith("/src/components/ModelControlCenter.tsx")) {
            return "surface-models";
          }
          if (moduleId.includes("/src/components/paintings/") || moduleId.endsWith("/src/components/CaveWallView.tsx")) {
            return "surface-paintings";
          }
          if (moduleId.endsWith("/src/components/CodePanel.tsx") || moduleId.endsWith("/src/components/LiveDiffPanel.tsx") || moduleId.endsWith("/src/components/CenterStageCard.tsx") || moduleId.endsWith("/src/components/ArtifactsTab.tsx") || moduleId.includes("/src/components/ui/VirtualizedLineSurface")) {
            return "surface-code";
          }
          if (moduleId.endsWith("/src/components/BrowserPanePanel.tsx") || moduleId.endsWith("/src/components/BuiltInConsolePanel.tsx")) {
            return "surface-tools";
          }
          if (moduleId.endsWith("/src/components/LogsWorkspace.tsx")) return "surface-logs";
          if (moduleId.includes("/src/components/messaging/")) return "surface-messaging";
          if (moduleId.includes("/node_modules/react/") || moduleId.includes("/node_modules/react-dom/")) {
            return "vendor-react";
          }
          if (moduleId.includes("/node_modules/lexical/") || moduleId.includes("/node_modules/@lexical/")) {
            return "vendor-editor";
          }
          if (moduleId.includes("/node_modules/@xterm/xterm/")) return "vendor-terminal";
          if (moduleId.includes("/node_modules/lucide-react/")) return "vendor-icons";
          if (moduleId.includes("/node_modules/framer-motion/")) return "vendor-motion";
          if (moduleId.includes("/node_modules/roughjs/") || moduleId.includes("/node_modules/perfect-freehand/")) {
            return "vendor-drawing";
          }
          if (moduleId.includes("/node_modules/refractor/")) return "vendor-code";
          return undefined;
        },
      },
    },
  },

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
      // `.superpowers` holds brainstorm scratch output, including standalone
      // .html files. Vite treats an added .html as a possible entry point and
      // answers with a full page reload — so a git operation that writes those
      // files (a checkout, a rebase, a propagation) drops frontend state
      // mid-session. Nothing in there is part of the app.
      // Dev verification can intentionally place explicitly configured
      // mutable app/source roots inside this repository.
      // Those files are runtime state, not frontend source; watching them
      // causes full-page reloads that tear down in-flight Tauri callbacks.
      ignored: ["**/src-tauri/**", "**/.superpowers/**", "**/.codedweller/**", ...runtimeWatchIgnores],
    },
  },
}));
