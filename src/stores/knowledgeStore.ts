import { create } from "zustand";
import {
  knowledgeCorrect,
  knowledgeDeleteNode,
  knowledgeSetBookmark,
  knowledgeSnapshot,
  type KnowledgeCorrectionPatch,
  type KnowledgeNode,
  type KnowledgeRegistry,
  type KnowledgeSnapshot,
} from "../ipc/knowledge";

interface KnowledgeStore {
  nodes: KnowledgeNode[];
  userModelNodes: KnowledgeNode[];
  registry: KnowledgeRegistry | null;
  loaded: boolean;
  loading: boolean;
  error: string | null;
  load: () => Promise<KnowledgeSnapshot>;
  toggleBookmark: (node: KnowledgeNode) => Promise<boolean>;
  correctNode: (nodeId: string, patch: KnowledgeCorrectionPatch) => Promise<boolean>;
  deleteNode: (nodeId: string) => Promise<boolean>;
}

export const useKnowledgeStore = create<KnowledgeStore>((set, get) => ({
  nodes: [],
  userModelNodes: [],
  registry: null,
  loaded: false,
  loading: false,
  error: null,
  load: async () => {
    set({ loading: true, error: null });
    try {
      const snapshot = await knowledgeSnapshot();
      set({
        nodes: snapshot.nodes,
        userModelNodes: snapshot.userModelNodes,
        registry: snapshot.registry,
        loaded: true,
        loading: false,
        error: null,
      });
      return snapshot;
    } catch (error) {
      const message = error instanceof Error ? error.message : "knowledge graph unavailable";
      set({ loading: false, error: message });
      throw error;
    }
  },
  toggleBookmark: async (node) => {
    const ok = await knowledgeSetBookmark(node.nodeId, !node.bookmarked);
    if (ok) await get().load();
    return ok;
  },
  correctNode: async (nodeId, patch) => {
    const ok = await knowledgeCorrect(nodeId, patch);
    if (ok) await get().load();
    return ok;
  },
  deleteNode: async (nodeId) => {
    const ok = await knowledgeDeleteNode(nodeId);
    if (ok) await get().load();
    return ok;
  },
}));
