import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");

describe("workstation top-right overlays", () => {
  test("the overflow menu and floating Workspace pane never render at the same time", () => {
    expect(appSource).toContain(
      "const [workstationMenuOpen, setWorkstationMenuOpen] = useState(false);",
    );
    expect(appSource).toContain(
      "<WorkstationMenuControl open={workstationMenuOpen} onOpenChange={setWorkstationMenuOpen} />",
    );
    expect(appSource).toContain(
      "workspace={workspaceOpen && !workstationMenuOpen && <ParentWorkspacePane",
    );
  });

  test("Workspace actions escapes the pane clipping boundary through a fixed portal", () => {
    expect(appSource).toContain("open && createPortal(");
    expect(appSource).toContain("data-workspace-menu-popup");
    expect(appSource).toContain('className="fixed z-[80]');
    expect(appSource).toContain("document.body");
  });
});
