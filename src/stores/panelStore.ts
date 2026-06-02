import { create } from "zustand";
import { PANEL_CONFIG, type PanelBounds, type PanelId, type PanelMode, type PanelRuntimeState } from "../panels/types";

const createInitialPanels = (): Record<PanelId, PanelRuntimeState> => ({
  viewport: {
    mode: "docked",
    bounds: PANEL_CONFIG.viewport.defaultBounds,
    alwaysOnTop: false,
    persisted: false,
  },
  taskBoard: {
    mode: "closed",
    bounds: PANEL_CONFIG.taskBoard.defaultBounds,
    alwaysOnTop: false,
    persisted: false,
  },
  taskDetails: {
    mode: "closed",
    bounds: PANEL_CONFIG.taskDetails.defaultBounds,
    alwaysOnTop: false,
    persisted: false,
  },
  console: {
    mode: "closed",
    bounds: PANEL_CONFIG.console.defaultBounds,
    alwaysOnTop: false,
    persisted: false,
  },
});

interface PanelStore {
  panels: Record<PanelId, PanelRuntimeState>;
  noThink: boolean;
  incognito: boolean;
  setPanelMode: (panelId: PanelId, mode: PanelMode) => void;
  setPanelBounds: (panelId: PanelId, bounds: PanelBounds, persisted: boolean) => void;
  setPanelAlwaysOnTop: (panelId: PanelId, alwaysOnTop: boolean) => void;
  toggleNoThink: () => void;
  toggleIncognito: () => void;
}

export const usePanelStore = create<PanelStore>((set) => ({
  panels: createInitialPanels(),
  noThink: false,
  incognito: false,
  setPanelMode: (panelId, mode) =>
    set((state) => ({
      panels: {
        ...state.panels,
        [panelId]: {
          ...state.panels[panelId],
          mode,
          alwaysOnTop: mode === "detached" ? state.panels[panelId].alwaysOnTop : false,
        },
      },
    })),
  setPanelBounds: (panelId, bounds, persisted) =>
    set((state) => ({
      panels: {
        ...state.panels,
        [panelId]: { ...state.panels[panelId], bounds, persisted },
      },
    })),
  setPanelAlwaysOnTop: (panelId, alwaysOnTop) =>
    set((state) => ({
      panels: {
        ...state.panels,
        [panelId]: { ...state.panels[panelId], alwaysOnTop },
      },
    })),
  toggleNoThink: () => set((state) => ({ noThink: !state.noThink })),
  toggleIncognito: () => set((state) => ({ incognito: !state.incognito })),
}));
