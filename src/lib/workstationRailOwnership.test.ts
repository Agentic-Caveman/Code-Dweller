import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

function appSource(): string {
  return readFileSync(resolve(import.meta.dir, "..", "App.tsx"), "utf8");
}

describe("workstation left rail ownership", () => {
  test("the rail belongs to the workstation, not an individual chat surface", () => {
    const app = appSource();
    const workstationStart = app.indexOf("function SessionWorkspaceLayout(");
    const workstationEnd = app.indexOf("function WorkstationRunActions(");
    const chatSurfaceStart = app.indexOf("function ChatSurface(");
    const chatSurfaceEnd = app.indexOf("function PanelDockLayer(");

    expect(workstationStart).toBeGreaterThanOrEqual(0);
    expect(workstationEnd).toBeGreaterThan(workstationStart);
    expect(chatSurfaceStart).toBeGreaterThanOrEqual(0);
    expect(chatSurfaceEnd).toBeGreaterThan(chatSurfaceStart);

    const workstation = app.slice(workstationStart, workstationEnd);
    const chatSurface = app.slice(chatSurfaceStart, chatSurfaceEnd);

    expect(workstation).toContain('<LeftRail activeView="chat" setActiveView={setActiveView} collapsed={navigationCollapsed} onToggle={onToggleNavigation} />');
    expect(workstation).toContain("data-workstation-surface-region");
    expect(workstation).toContain("left-[var(--app-nav-width)]");
    expect(app).toContain("data-left-rail");
    expect(app).toContain("cd-navigation-sidebar absolute bottom-0 left-0 top-0 z-[120]");
    expect(app).toContain('data-nav-collapsed={collapsed}');
    expect(app).toContain("NAV_EXPANDED_WIDTH = \"244px\"");
    expect(app).toContain("NAV_COLLAPSED_WIDTH = \"60px\"");
    expect(app).toContain("data-navigation-collapse");
    expect(app).toContain('data-session-sidebar="chat"');
    expect(app).toContain("z-[110] flex w-[clamp(340px,32vw,380px)]");
    const drawerStart = app.indexOf("function ChatSessionsDrawer(");
    expect(drawerStart).toBeGreaterThanOrEqual(0);
    expect(app.slice(drawerStart, drawerStart + 2_500)).toContain(
      "useEffect(() => suppressNativeSurfaces(), [])",
    );
    const drawer = app.slice(drawerStart, app.indexOf("function CompactSessionRow(", drawerStart));
    expect(drawer).toContain('document.addEventListener("pointerdown", dismissOnOutsidePointer, true)');
    expect(drawer).toContain("shouldDismissSessionsDrawerPointer(target, drawerRef.current)");
    expect(app).toContain('data-chat-drawer-toggle={chatActsAsDrawer ? "true" : undefined}');
    const load = drawer.slice(drawer.indexOf("const handleLoad = async"), drawer.indexOf("const handleOpenWorkstation = async"));
    expect(load.indexOf("onClose();")).toBeGreaterThanOrEqual(0);
    expect(load.indexOf("onClose();")).toBeLessThan(load.indexOf("await openSessionInCleanWorkstation(sessionId)"));
    expect(load).toContain("void markSessionAttentionRead(");
    expect(workstation).not.toContain("showLeftRail=");
    expect(chatSurface).not.toContain("<LeftRail");
    expect(chatSurface).not.toContain("showLeftRail");
  });
});
