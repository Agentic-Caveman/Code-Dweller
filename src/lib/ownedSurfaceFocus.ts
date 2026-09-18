export interface OwnedSurface {
  surfaceId: string;
  sessionId: string;
  panelId?: string;
  focused: boolean;
}

export interface OwnedSurfaceFocusRegistry {
  register: (surfaceId: string, sessionId: string, panelId?: string) => () => void;
  setFocused: (surfaceId: string, focused: boolean) => void;
  isOwnerFocused: (sessionId: string) => boolean;
  snapshot: () => OwnedSurface[];
}

/**
 * Tracks focus against the surface's immutable owner. A main-window session
 * switch only registers a new surface state; it never rebinds a detached
 * surface, so a focused owner can suppress duplicate toast/OS notifications.
 */
export function createOwnedSurfaceFocusRegistry(): OwnedSurfaceFocusRegistry {
  const surfaces = new Map<string, OwnedSurface>();

  return {
    register: (surfaceId, sessionId, panelId) => {
      if (!surfaceId.trim() || !sessionId.trim()) return () => undefined;
      surfaces.set(surfaceId, { surfaceId, sessionId, panelId, focused: false });
      return () => {
        surfaces.delete(surfaceId);
      };
    },
    setFocused: (surfaceId, focused) => {
      const surface = surfaces.get(surfaceId);
      if (surface) surface.focused = focused;
    },
    isOwnerFocused: (sessionId) =>
      [...surfaces.values()].some((surface) => surface.sessionId === sessionId && surface.focused),
    snapshot: () => [...surfaces.values()].map((surface) => ({ ...surface })),
  };
}
