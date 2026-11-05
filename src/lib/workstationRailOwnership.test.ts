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

    expect(workstation).toContain('<LeftRail activeView="chat" setActiveView={setActiveView} />');
    expect(workstation).toContain("data-workstation-surface-region");
    expect(workstation).toContain("left-[60px]");
    expect(app).toContain("data-left-rail");
    expect(app).toContain("z-[120] flex w-[60px]");
    expect(app).toContain('data-session-sidebar="chat"');
    expect(app).toContain("z-[110] flex w-[clamp(340px,32vw,380px)]");
    const drawerStart = app.indexOf("function ChatSessionsDrawer(");
    expect(drawerStart).toBeGreaterThanOrEqual(0);
    expect(app.slice(drawerStart, drawerStart + 2_500)).toContain(
      "useEffect(() => suppressNativeSurfaces(), [])",
    );
    expect(workstation).not.toContain("showLeftRail=");
    expect(chatSurface).not.toContain("<LeftRail");
    expect(chatSurface).not.toContain("showLeftRail");
  });
});
