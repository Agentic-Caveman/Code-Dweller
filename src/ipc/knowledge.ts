import { invoke } from "../diagnostics/transitionInstrumentation";

export const KNOWLEDGE_COMMANDS = {
  snapshot: "knowledge_snapshot",
  registerType: "knowledge_register_type",
  registerEdgeType: "knowledge_register_edge_type",
  setBookmark: "knowledge_set_bookmark",
  correct: "knowledge_correct",
  deleteNode: "knowledge_delete_node",} as const;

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

export interface KnowledgeCorrectionPatch {
  title?: string;
  summary?: string;
  content?: string;
  confidence?: number;
}

export interface KnowledgeSnapshot {
  nodes: KnowledgeNode[];
  userModelNodes: KnowledgeNode[];
  registry: KnowledgeRegistry;
  index: KnowledgeIndexEntry[];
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

export async function knowledgeSetBookmark(nodeId: string, bookmarked: boolean): Promise<boolean> {
  return invoke<boolean>(KNOWLEDGE_COMMANDS.setBookmark, { nodeId, bookmarked });
}

export async function knowledgeCorrect(nodeId: string, patch: KnowledgeCorrectionPatch): Promise<boolean> {
  return invoke<boolean>(KNOWLEDGE_COMMANDS.correct, { nodeId, patch });
}

export async function knowledgeDeleteNode(nodeId: string): Promise<boolean> {
  return invoke<boolean>(KNOWLEDGE_COMMANDS.deleteNode, { nodeId });
}

