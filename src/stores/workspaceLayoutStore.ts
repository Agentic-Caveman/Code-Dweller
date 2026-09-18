import { create } from "zustand";

/**
 * Every panel is a surface in the workspace grid.
 *
 * There is no second class of "docked" panel floating over the chat: the
 * browser, the console, the agent roster and the project tree open as tabs
 * beside the conversation, so they are resizable by the same dividers,
 * movable by the same drag, and interchangeable in the same tab groups as
 * the diff and artifacts views that were already grid-hosted.
 */
export type WorkspaceSurfaceKind =
  | "main"
  | "subagent"
  | "diff"
  | "files"
  | "artifacts"
  | "browser"
  | "console"
  | "agents"
  | "projectRoot";

export type WorkspaceSurface = {
  id: string;
  kind: WorkspaceSurfaceKind;
  title: string;
  resourceId?: string;
  /** Panels retain their session owner when moved beside another conversation. */
  ownerSessionId?: string;
};

export type WorkspaceTabGroup = {
  type: "tabs";
  id: string;
  tabs: WorkspaceSurface[];
  activeId: string;
};

export type WorkspaceSplit = {
  type: "split";
  id: string;
  axis: "row" | "column";
  ratio: number;
  first: WorkspaceLayoutNode;
  second: WorkspaceLayoutNode;
};

export type WorkspaceLayoutNode = WorkspaceTabGroup | WorkspaceSplit;
export type WorkspaceDropZone = "center" | "left" | "right" | "top" | "bottom";
export type WorkspaceRestorePolicy = "restore" | "clean";
export type WorkspaceRect = { x: number; y: number; width: number; height: number };
export type WorkspaceGroupPlacement = { group: WorkspaceTabGroup; rect: WorkspaceRect };
export type WorkspaceSplitPlacement = { split: WorkspaceSplit; rect: WorkspaceRect };

export const MAIN_WORKSPACE_SURFACE: WorkspaceSurface = {
  id: "main",
  kind: "main",
  title: "Main Agent",
};

const RESTORE_POLICY_KEY = "codedweller.workspace.restore-policy.v1";
const LAYOUT_KEY_PREFIX = "codedweller.workspace.layout.v1:";
export const WORKSTATION_LAYOUT_ID = "__workstation__";
export const WORKSTATION_PANEL_ROUTING_PREFIX = "panel:";

export function sessionSurfaceRoutingId(surfaceId: string): string {
  return surfaceId === MAIN_WORKSPACE_SURFACE.id ? "surface-1" : surfaceId;
}

export function sessionPanelSurfaceId(sessionId: string, panelId: string): string {
  return `${sessionId}:${panelId}`;
}

export function workstationPanelRoutingId(surfaceId: string): string {
  return `${WORKSTATION_PANEL_ROUTING_PREFIX}${surfaceId}`;
}

export function isWorkstationPanelRoutingId(surfaceId: string): boolean {
  return surfaceId.startsWith(WORKSTATION_PANEL_ROUTING_PREFIX);
}
let nodeOrdinal = 0;

function nodeId(prefix: "tabs" | "split"): string {
  nodeOrdinal += 1;
  return `${prefix}-${Date.now().toString(36)}-${nodeOrdinal.toString(36)}`;
}

export function createWorkspaceTabGroup(tabs: WorkspaceSurface[]): WorkspaceTabGroup {
  return {
    type: "tabs",
    id: nodeId("tabs"),
    tabs,
    activeId: tabs[0]?.id ?? "",
  };
}

export function defaultWorkspaceLayout(): WorkspaceLayoutNode {
  return createWorkspaceTabGroup([MAIN_WORKSPACE_SURFACE]);
}

export function workspaceSurfaces(node: WorkspaceLayoutNode): WorkspaceSurface[] {
  return node.type === "tabs"
    ? node.tabs
    : [...workspaceSurfaces(node.first), ...workspaceSurfaces(node.second)];
}

export function workspaceGroups(node: WorkspaceLayoutNode): WorkspaceTabGroup[] {
  return node.type === "tabs"
    ? [node]
    : [...workspaceGroups(node.first), ...workspaceGroups(node.second)];
}

export function workspaceLayoutGeometry(
  node: WorkspaceLayoutNode,
  rect: WorkspaceRect = { x: 0, y: 0, width: 1, height: 1 },
): { groups: WorkspaceGroupPlacement[]; splits: WorkspaceSplitPlacement[] } {
  if (node.type === "tabs") return { groups: [{ group: node, rect }], splits: [] };
  const firstRect = node.axis === "row"
    ? { ...rect, width: rect.width * node.ratio }
    : { ...rect, height: rect.height * node.ratio };
  const secondRect = node.axis === "row"
    ? { ...rect, x: rect.x + firstRect.width, width: rect.width - firstRect.width }
    : { ...rect, y: rect.y + firstRect.height, height: rect.height - firstRect.height };
  const first = workspaceLayoutGeometry(node.first, firstRect);
  const second = workspaceLayoutGeometry(node.second, secondRect);
  return {
    groups: [...first.groups, ...second.groups],
    splits: [{ split: node, rect }, ...first.splits, ...second.splits],
  };
}

function mapNode(
  node: WorkspaceLayoutNode,
  visit: (candidate: WorkspaceLayoutNode) => WorkspaceLayoutNode,
): WorkspaceLayoutNode {
  const mapped = node.type === "split"
    ? { ...node, first: mapNode(node.first, visit), second: mapNode(node.second, visit) }
    : node;
  return visit(mapped);
}

export function activateWorkspaceSurface(
  node: WorkspaceLayoutNode,
  surfaceId: string,
): WorkspaceLayoutNode {
  return mapNode(node, (candidate) => candidate.type === "tabs" && candidate.tabs.some((tab) => tab.id === surfaceId)
    ? { ...candidate, activeId: surfaceId }
    : candidate);
}

function removeWorkspaceSurface(
  node: WorkspaceLayoutNode,
  surfaceId: string,
): WorkspaceLayoutNode | null {
  if (node.type === "tabs") {
    const tabs = node.tabs.filter((tab) => tab.id !== surfaceId);
    if (tabs.length === 0) return null;
    return {
      ...node,
      tabs,
      activeId: node.activeId === surfaceId ? tabs[tabs.length - 1].id : node.activeId,
    };
  }
  const first = removeWorkspaceSurface(node.first, surfaceId);
  const second = removeWorkspaceSurface(node.second, surfaceId);
  if (!first) return second;
  if (!second) return first;
  return { ...node, first, second };
}

function addToGroup(
  node: WorkspaceLayoutNode,
  groupId: string,
  surface: WorkspaceSurface,
): WorkspaceLayoutNode {
  return mapNode(node, (candidate) => candidate.type === "tabs" && candidate.id === groupId
    ? { ...candidate, tabs: [...candidate.tabs, surface], activeId: surface.id }
    : candidate);
}

function splitGroup(
  node: WorkspaceLayoutNode,
  groupId: string,
  surface: WorkspaceSurface,
  zone: Exclude<WorkspaceDropZone, "center">,
): WorkspaceLayoutNode {
  return mapNode(node, (candidate) => {
    if (candidate.type !== "tabs" || candidate.id !== groupId) return candidate;
    const incoming = createWorkspaceTabGroup([surface]);
    const before = zone === "left" || zone === "top";
    return {
      type: "split",
      id: nodeId("split"),
      axis: zone === "left" || zone === "right" ? "row" : "column",
      ratio: 0.5,
      first: before ? incoming : candidate,
      second: before ? candidate : incoming,
    };
  });
}

export function openWorkspaceSurface(
  node: WorkspaceLayoutNode,
  surface: WorkspaceSurface,
): WorkspaceLayoutNode {
  if (workspaceSurfaces(node).some((candidate) => candidate.id === surface.id)) {
    return activateWorkspaceSurface(node, surface.id);
  }
  const groups = workspaceGroups(node);
  const secondary = groups.find((group) => !group.tabs.some((tab) => tab.kind === "main"));
  if (secondary) return addToGroup(node, secondary.id, surface);
  return {
    type: "split",
    id: nodeId("split"),
    axis: "row",
    ratio: 0.5,
    first: node,
    second: createWorkspaceTabGroup([surface]),
  };
}

export function closeWorkspaceSurface(
  node: WorkspaceLayoutNode,
  surfaceId: string,
): WorkspaceLayoutNode {
  return removeWorkspaceSurface(node, surfaceId) ?? defaultWorkspaceLayout();
}

export function moveWorkspaceSurface(
  node: WorkspaceLayoutNode,
  surfaceId: string,
  targetGroupId: string,
  zone: WorkspaceDropZone,
): WorkspaceLayoutNode {
  const surface = workspaceSurfaces(node).find((candidate) => candidate.id === surfaceId);
  const sourceGroup = workspaceGroups(node).find((group) => group.tabs.some((tab) => tab.id === surfaceId));
  if (!surface || !sourceGroup) return node;
  if (sourceGroup.id === targetGroupId && (zone === "center" || sourceGroup.tabs.length === 1)) {
    return activateWorkspaceSurface(node, surfaceId);
  }
  const removed = removeWorkspaceSurface(node, surfaceId);
  if (!removed) return node;
  const targetStillExists = workspaceGroups(removed).some((group) => group.id === targetGroupId);
  if (!targetStillExists) return node;
  return zone === "center"
    ? addToGroup(removed, targetGroupId, surface)
    : splitGroup(removed, targetGroupId, surface, zone);
}

export function resizeWorkspaceSplit(
  node: WorkspaceLayoutNode,
  splitId: string,
  ratio: number,
): WorkspaceLayoutNode {
  const clamped = Math.max(0.2, Math.min(0.8, ratio));
  return mapNode(node, (candidate) => candidate.type === "split" && candidate.id === splitId
    ? { ...candidate, ratio: clamped }
    : candidate);
}

export function sanitizeWorkspaceLayout(
  node: WorkspaceLayoutNode,
  validSurfaceIds: ReadonlySet<string>,
): WorkspaceLayoutNode {
  const seen = new Set<string>();
  const sanitize = (candidate: WorkspaceLayoutNode): WorkspaceLayoutNode | null => {
    if (candidate.type === "tabs") {
      const tabs = candidate.tabs.filter((tab) => {
        if (!validSurfaceIds.has(tab.id) || seen.has(tab.id)) return false;
        seen.add(tab.id);
        return true;
      });
      if (tabs.length === 0) return null;
      return {
        ...candidate,
        tabs,
        activeId: tabs.some((tab) => tab.id === candidate.activeId) ? candidate.activeId : tabs[0].id,
      };
    }
    const first = sanitize(candidate.first);
    const second = sanitize(candidate.second);
    if (!first) return second;
    if (!second) return first;
    return { ...candidate, ratio: Math.max(0.2, Math.min(0.8, candidate.ratio)), first, second };
  };

  const cleaned = sanitize(node);
  if (!cleaned || !workspaceSurfaces(cleaned).some((surface) => surface.kind === "main")) return defaultWorkspaceLayout();
  return cleaned;
}

function persistedLayout(sessionId: string): WorkspaceLayoutNode | null {
  try {
    const raw = window.localStorage.getItem(`${LAYOUT_KEY_PREFIX}${sessionId}`);
    return raw ? JSON.parse(raw) as WorkspaceLayoutNode : null;
  } catch {
    return null;
  }
}

function persistLayout(sessionId: string, layout: WorkspaceLayoutNode): void {
  try {
    window.localStorage.setItem(`${LAYOUT_KEY_PREFIX}${sessionId}`, JSON.stringify(layout));
  } catch {
    // Layout persistence is helpful, never a reason to break chat.
  }
}

function initialRestorePolicy(): WorkspaceRestorePolicy {
  try {
    return window.localStorage.getItem(RESTORE_POLICY_KEY) === "clean" ? "clean" : "restore";
  } catch {
    return "restore";
  }
}

type WorkspaceLayoutStore = {
  restoreWorkstation: () => WorkspaceLayoutNode;
  replaceLayout: (layoutId: string, layout: WorkspaceLayoutNode) => void;
  bindSessionSurface: (routingId: string, sessionId: string | null, title?: string) => void;
  /** Drop everything held for a session the backend no longer has. */
  forgetSession: (sessionId: string) => void;
  layoutsBySession: Record<string, WorkspaceLayoutNode>;
  restorePolicy: WorkspaceRestorePolicy;
  ensureSession: (sessionId: string, validSurfaceIds: ReadonlySet<string>) => void;
  openSurface: (sessionId: string, surface: WorkspaceSurface) => void;
  activateSurface: (sessionId: string, surfaceId: string) => void;
  closeView: (sessionId: string, surfaceId: string) => void;
  moveSurface: (sessionId: string, surfaceId: string, targetGroupId: string, zone: WorkspaceDropZone) => void;
  resizeSplit: (sessionId: string, splitId: string, ratio: number) => void;
  resetLayout: (sessionId: string) => void;
  setRestorePolicy: (policy: WorkspaceRestorePolicy) => void;
};

function updateSessionLayout(
  set: (updater: (state: WorkspaceLayoutStore) => Partial<WorkspaceLayoutStore>) => void,
  sessionId: string,
  change: (layout: WorkspaceLayoutNode) => WorkspaceLayoutNode,
): void {
  set((state) => {
    const layout = change(state.layoutsBySession[sessionId] ?? defaultWorkspaceLayout());
    persistLayout(sessionId, layout);
    return { layoutsBySession: { ...state.layoutsBySession, [sessionId]: layout } };
  });
}

export const useWorkspaceLayoutStore = create<WorkspaceLayoutStore>((set) => ({
  layoutsBySession: {},
  restoreWorkstation: () => {
    const state = useWorkspaceLayoutStore.getState();
    const source = state.layoutsBySession[WORKSTATION_LAYOUT_ID]
      ?? (state.restorePolicy === "restore" ? persistedLayout(WORKSTATION_LAYOUT_ID) : null)
      ?? defaultWorkspaceLayout();
    const layout = sanitizeWorkspaceLayout(source, new Set(workspaceSurfaces(source).map((surface) => surface.id)));
    state.replaceLayout(WORKSTATION_LAYOUT_ID, layout);
    return layout;
  },
  replaceLayout: (layoutId, layout) => updateSessionLayout(set, layoutId, () => layout),
  bindSessionSurface: (routingId, sessionId, title) => {
    const layout = useWorkspaceLayoutStore.getState().layoutsBySession[WORKSTATION_LAYOUT_ID];
    const surface = layout && workspaceSurfaces(layout).find((candidate) =>
      candidate.kind === "main" && sessionSurfaceRoutingId(candidate.id) === routingId);
    if (!surface || (surface.resourceId === (sessionId ?? undefined) && (!title || surface.title === title))) return;
    updateSessionLayout(set, WORKSTATION_LAYOUT_ID, (node) => mapNode(node, (candidate) => candidate.type === "tabs"
      ? { ...candidate, tabs: candidate.tabs.map((tab) => tab.id === surface.id
        ? { ...tab, resourceId: sessionId ?? undefined, title: title || (sessionId ? tab.title : "New session") }
        : tab) }
      : candidate));
  },

  forgetSession: (sessionId) =>
    set((state) => {
      const layoutsBySession = { ...state.layoutsBySession };
      delete layoutsBySession[sessionId];
      const workstation = layoutsBySession[WORKSTATION_LAYOUT_ID];
      if (workstation) {
        let layout = workstation;
        for (const surface of workspaceSurfaces(workstation)) {
          if (surface.ownerSessionId === sessionId || surface.resourceId === sessionId) {
            layout = closeWorkspaceSurface(layout, surface.id);
          }
        }
        if (!workspaceSurfaces(layout).some((surface) => surface.kind === "main")) {
          layout = openWorkspaceSurface(layout, MAIN_WORKSPACE_SURFACE);
        }
        layoutsBySession[WORKSTATION_LAYOUT_ID] = layout;
        persistLayout(WORKSTATION_LAYOUT_ID, layout);
      }
      return { layoutsBySession };
    }),
  restorePolicy: initialRestorePolicy(),
  ensureSession: (sessionId, validSurfaceIds) => set((state) => {
    const current = state.layoutsBySession[sessionId];
    const source = current
      ?? (state.restorePolicy === "restore" ? persistedLayout(sessionId) : null)
      ?? defaultWorkspaceLayout();
    const layout = sanitizeWorkspaceLayout(source, validSurfaceIds);
    if (current && JSON.stringify(current) === JSON.stringify(layout)) return state;
    return { layoutsBySession: { ...state.layoutsBySession, [sessionId]: layout } };
  }),
  openSurface: (sessionId, surface) => updateSessionLayout(set, sessionId, (layout) => openWorkspaceSurface(layout, surface)),
  activateSurface: (sessionId, surfaceId) => updateSessionLayout(set, sessionId, (layout) => activateWorkspaceSurface(layout, surfaceId)),
  closeView: (sessionId, surfaceId) => updateSessionLayout(set, sessionId, (layout) => closeWorkspaceSurface(layout, surfaceId)),
  moveSurface: (sessionId, surfaceId, targetGroupId, zone) => updateSessionLayout(
    set,
    sessionId,
    (layout) => moveWorkspaceSurface(layout, surfaceId, targetGroupId, zone),
  ),
  resizeSplit: (sessionId, splitId, ratio) => updateSessionLayout(set, sessionId, (layout) => resizeWorkspaceSplit(layout, splitId, ratio)),
  resetLayout: (sessionId) => updateSessionLayout(set, sessionId, (layout) => {
    if (sessionId !== WORKSTATION_LAYOUT_ID) return defaultWorkspaceLayout();
    const surfaces = workspaceSurfaces(layout);
    return surfaces.slice(1).reduce(openWorkspaceSurface, createWorkspaceTabGroup([surfaces[0] ?? MAIN_WORKSPACE_SURFACE]));
  }),
  setRestorePolicy: (restorePolicy) => {
    try {
      window.localStorage.setItem(RESTORE_POLICY_KEY, restorePolicy);
    } catch {
      // Keep the live preference even when the webview cannot persist it.
    }
    set({ restorePolicy });
  },
}));

/** Session-owned content in the shared workstation uses the same tree operations. */
export function openSessionWorkspaceSurface(sessionId: string, surface: WorkspaceSurface): void {
  useWorkspaceLayoutStore.getState().openSurface(WORKSTATION_LAYOUT_ID, {
    ...surface,
    id: sessionPanelSurfaceId(sessionId, surface.id),
    ownerSessionId: sessionId,
  });
}

export function closeSessionWorkspaceSurface(sessionId: string, surfaceId: string): void {
  useWorkspaceLayoutStore.getState().closeView(WORKSTATION_LAYOUT_ID, sessionPanelSurfaceId(sessionId, surfaceId));
}

export function sessionWorkspaceHasSurface(sessionId: string | null, surfaceId: string): boolean {
  const layout = useWorkspaceLayoutStore.getState().layoutsBySession[WORKSTATION_LAYOUT_ID];
  return Boolean(sessionId && layout && workspaceSurfaces(layout).some((surface) =>
    surface.id === sessionPanelSurfaceId(sessionId, surfaceId)));
}
