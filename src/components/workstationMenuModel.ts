export type WorkstationMenuAction =
  | "newSessionPanel"
  | "artifacts"
  | "projectRoot"
  | "console"
  | "cavePainting";

export interface WorkstationMenuItem {
  action: WorkstationMenuAction;
  title: string;
  keyHint: string | null;
}

/**
 * The overflow menu in the top-right chrome.
 *
 * This replaced the Tools drawer, which had become a second copy of every way
 * into the app: Subagents duplicated the Workspace pane, Browser duplicated
 * its own top-right control, Viewport named a surface that no longer exists as
 * a destination, and Sessions duplicated the left rail's own tab. What is left
 * is the set of destinations with exactly one entrance each.
 *
 * Browser is deliberately absent: it already has a dedicated control up there.
 */
export function buildWorkstationMenuItems(shortcutsWired: boolean): WorkstationMenuItem[] {
  return [
    { action: "newSessionPanel", title: "New session panel", keyHint: null },
    { action: "artifacts", title: "Artifacts", keyHint: null },
    { action: "projectRoot", title: "Project Folder", keyHint: null },
    { action: "console", title: "Terminal", keyHint: shortcutsWired ? "Ctrl+`" : null },
    { action: "cavePainting", title: "Cave Painting", keyHint: "Ctrl+Alt+P" },
  ];
}
