import { create } from "zustand";

interface PermissionSurfaceRegistry {
  /**
   * One count per session with at least one mounted in-context permission
   * surface. Counts, not booleans, because the same session can legitimately be
   * open in more than one surface and the last one closing must not hide the
   * prompt the others still render.
   */
  mountedBySession: Record<string, number>;
  register: (sessionId: string | null | undefined) => () => void;
  reset: () => void;
}

export const usePermissionSurfaceRegistry = create<PermissionSurfaceRegistry>((set, get) => ({
  mountedBySession: {},
  register: (sessionId) => {
    const key = sessionId?.trim();
    if (!key) return () => undefined;
    set((state) => ({
      mountedBySession: {
        ...state.mountedBySession,
        [key]: (state.mountedBySession[key] ?? 0) + 1,
      },
    }));
    return () => {
      const current = get().mountedBySession[key];
      if (!current) return;
      set((state) => {
        const next = { ...state.mountedBySession };
        if (current <= 1) delete next[key];
        else next[key] = current - 1;
        return { mountedBySession: next };
      });
    };
  },
  reset: () => set({ mountedBySession: {} }),
}));
