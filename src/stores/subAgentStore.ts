import { create } from "zustand";
import { subAgentSnapshot, type AgentLaneRecord, type SubAgentSnapshot } from "../ipc/subAgents";

interface SubAgentStore {
  lanes: AgentLaneRecord[];
  tasks: unknown[];
  phaseRegistry: unknown | null;
  parentTaskId: string | null;
  planSummary: string | null;
  loaded: boolean;
  loading: boolean;
  error: string | null;
  load: () => Promise<SubAgentSnapshot>;
}

export const useSubAgentStore = create<SubAgentStore>((set) => ({
  lanes: [],
  tasks: [],
  phaseRegistry: null,
  parentTaskId: null,
  planSummary: null,
  loaded: false,
  loading: false,
  error: null,
  load: async () => {
    set({ loading: true, error: null });
    try {
      const snapshot = await subAgentSnapshot();
      set({
        lanes: snapshot.lanes,
        tasks: snapshot.tasks,
        phaseRegistry: snapshot.phaseRegistry ?? null,
        parentTaskId: snapshot.parentTaskId ?? null,
        planSummary: snapshot.planSummary ?? null,
        loaded: true,
        loading: false,
        error: null,
      });
      return snapshot;
    } catch (error) {
      const message = error instanceof Error ? error.message : "sub-agent snapshot unavailable";
      set({ loading: false, error: message });
      throw error;
    }
  },
}));
