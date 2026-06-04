import { useState, useCallback } from "react";
import {
  knowledgeCorrect,
  knowledgeDeleteNode,
  knowledgeSetBookmark,
  knowledgeSnapshot,
  type KnowledgeCorrectionPatch,
  type KnowledgeNode,
  type KnowledgeRegistry,
  } from "../ipc/knowledge";

export function useKnowledge() {
  const [nodes, setNodes] = useState<KnowledgeNode[]>([]);
  const [userModelNodes, setUserModelNodes] = useState<KnowledgeNode[]>([]);
  const [registry, setRegistry] = useState<KnowledgeRegistry | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const snapshot = await knowledgeSnapshot();
      setNodes(snapshot.nodes);
      setUserModelNodes(snapshot.userModelNodes);
      setRegistry(snapshot.registry);
      setLoaded(true);
      setLoading(false);
      return snapshot;
    } catch (e) {
      const message = e instanceof Error ? e.message : "knowledge graph unavailable";
      setLoading(false);
      setError(message);
      throw e;
    }
  }, []);

  const toggleBookmark = useCallback(async (node: KnowledgeNode) => {
    const ok = await knowledgeSetBookmark(node.nodeId, !node.bookmarked);
    if (ok) await load();
    return ok;
  }, [load]);

  const correctNode = useCallback(async (nodeId: string, patch: KnowledgeCorrectionPatch) => {
    const ok = await knowledgeCorrect(nodeId, patch);
    if (ok) await load();
    return ok;
  }, [load]);

  const deleteNode = useCallback(async (nodeId: string) => {
    const ok = await knowledgeDeleteNode(nodeId);
    if (ok) await load();
    return ok;
  }, [load]);

  return {
    nodes,
    userModelNodes,
    registry,
    loaded,
    loading,
    error,
    load,
    toggleBookmark,
    correctNode,
    deleteNode,
  };
}
