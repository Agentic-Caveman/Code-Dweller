import { invoke } from "../diagnostics/transitionInstrumentation";

export const KNOWLEDGE_COMMANDS = {
  snapshot: "knowledge_snapshot",
  query: "knowledge_query",
  search: "knowledge_search",
  write: "knowledge_write",
  getNode: "knowledge_get_node",
  getUserModel: "knowledge_get_user_model",
  getRegistry: "knowledge_get_registry",
  registerType: "knowledge_register_type",
  registerEdgeType: "knowledge_register_edge_type",
  setBookmark: "knowledge_set_bookmark",
  correct: "knowledge_correct",
  deleteNode: "knowledge_delete_node",
  runProbe: "knowledge_run_probe",
} as const;

export interface KnowledgeEdge {
  type: string;
  targetNodeId: string;
}

export interface KnowledgeNode {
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
  edges: KnowledgeEdge[];
}

export interface KnowledgeIndexEntry {
  nodeId: string;
  type: string;
  title: string;
  summary: string;
  bookmarked: boolean;
  updatedAt: string;
  relatedTo: string[];
}

export interface KnowledgeNodeTypeDef {
  name: string;
  description: string;
}

export interface KnowledgeEdgeTypeDef {
  name: string;
  description: string;
  direction: string;
}

export interface KnowledgeRegistry {
  nodeTypes: KnowledgeNodeTypeDef[];
  edgeTypes: KnowledgeEdgeTypeDef[];
  nodeShape: Record<string, string>;
}

export interface KnowledgeWriteInput {
  nodeId: string;
  type: string;
  title: string;
  summary: string;
  content: string;
  edges?: KnowledgeEdge[];
  confidence?: number;
  bookmarked?: boolean;
}

export interface KnowledgeWriteOptions {
  sessionId?: string;
  bypassReason?: "seed" | "import";
  incognito?: boolean;
}

export interface KnowledgeWriteResult {
  ok: boolean;
  nodeId: string;
  created: boolean;
  reason?: string | null;
  snapshotId?: string | null;
}

export interface KnowledgeSearchHit {
  entry: KnowledgeIndexEntry;
  score: number;
}

export interface KnowledgeQueryOptions {
  type?: string;
  context?: string;
  sessionId?: string;
  incrementAccess?: boolean;
  limit?: number;
}

export interface KnowledgeSearchOptions {
  sessionId?: string;
  limit?: number;
}

export interface KnowledgeCorrectionPatch {
  title?: string;
  summary?: string;
  content?: string;
  confidence?: number;
}

export interface RegisterNodeTypeInput {
  name: string;
  description: string;
  exampleNodeIds: string[];
}

export interface RegisterEdgeTypeInput {
  name: string;
  description: string;
  direction: string;
}

export interface RegisterTypeResult {
  ok: boolean;
  reason?: string | null;
}

export interface KnowledgeSnapshot {
  nodes: KnowledgeNode[];
  userModelNodes: KnowledgeNode[];
  registry: KnowledgeRegistry;
  index: KnowledgeIndexEntry[];
}

export interface KnowledgeProbeSummary {
  chunk: "T-21";
  dataRoot: string;
  registryHasTenNodeTypes: boolean;
  registryHasTenEdgeTypes: boolean;
  writeAbortsOnSnapshotFailure: boolean;
  searchBeforeWriteEnforced: boolean;
  atomicWriteCrashSafe: boolean;
  bookmarkThresholdAutoFlip: boolean;
  concurrencyLockPreventsRace: boolean;
  queryIndexOnly: boolean;
  internalBypassOnlySeedImport: boolean;
  toolExecutorWired: boolean;
  knowledgePanelUi: boolean;
  browserDomConfirmed: boolean;
  nodeId: string;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(`${path} returned HTTP ${response.status}`);
  return response.json() as Promise<T>;
}

export async function knowledgeSnapshot(): Promise<KnowledgeSnapshot> {
  if (hasTauriRuntime()) return invoke<KnowledgeSnapshot>(KNOWLEDGE_COMMANDS.snapshot);
  return fetchJson<KnowledgeSnapshot>("/__codedweller/knowledge-state");
}

export async function knowledgeQuery(options: KnowledgeQueryOptions = {}): Promise<KnowledgeSearchHit[]> {
  return invoke<KnowledgeSearchHit[]>(KNOWLEDGE_COMMANDS.query, { options });
}

export async function knowledgeSearch(
  query: string,
  options: KnowledgeSearchOptions = {},
): Promise<KnowledgeIndexEntry[]> {
  return invoke<KnowledgeIndexEntry[]>(KNOWLEDGE_COMMANDS.search, { query, options });
}

export async function knowledgeWrite(
  input: KnowledgeWriteInput,
  options: KnowledgeWriteOptions = {},
): Promise<KnowledgeWriteResult> {
  return invoke<KnowledgeWriteResult>(KNOWLEDGE_COMMANDS.write, { input, options });
}

export async function knowledgeGetNode(
  nodeId: string,
  sessionId?: string,
  incrementAccess = true,
): Promise<KnowledgeNode | null> {
  return invoke<KnowledgeNode | null>(KNOWLEDGE_COMMANDS.getNode, { nodeId, sessionId, incrementAccess });
}

export async function knowledgeGetUserModel(): Promise<KnowledgeNode[]> {
  return invoke<KnowledgeNode[]>(KNOWLEDGE_COMMANDS.getUserModel);
}

export async function knowledgeGetRegistry(): Promise<KnowledgeRegistry> {
  return invoke<KnowledgeRegistry>(KNOWLEDGE_COMMANDS.getRegistry);
}

export async function knowledgeSetBookmark(nodeId: string, bookmarked: boolean): Promise<boolean> {
  return invoke<boolean>(KNOWLEDGE_COMMANDS.setBookmark, { nodeId, bookmarked });
}

export async function knowledgeCorrect(nodeId: string, patch: KnowledgeCorrectionPatch): Promise<boolean> {
  return invoke<boolean>(KNOWLEDGE_COMMANDS.correct, { nodeId, patch });
}

export async function knowledgeDeleteNode(nodeId: string): Promise<boolean> {
  return invoke<boolean>(KNOWLEDGE_COMMANDS.deleteNode, { nodeId });
}

export async function knowledgeRunProbe(): Promise<KnowledgeProbeSummary> {
  if (hasTauriRuntime()) return invoke<KnowledgeProbeSummary>(KNOWLEDGE_COMMANDS.runProbe);
  return fetchJson<KnowledgeProbeSummary>("/__codedweller/knowledge-verification-state");
}
