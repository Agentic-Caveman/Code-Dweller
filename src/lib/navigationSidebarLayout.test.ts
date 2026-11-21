import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

function source(path: string): string {
  return readFileSync(resolve(import.meta.dir, "..", path), "utf8");
}

describe("expanded navigation sidebar positioning", () => {
  test("sessions drawer meets the title bar without a top gap", () => {
    const app = source("App.tsx");
    const drawer = app.slice(app.indexOf("function ChatSessionsDrawer("), app.indexOf("function CompactSessionRow("));
    expect(drawer).toContain('data-session-sidebar="chat"');
    expect(drawer).toMatch(/data-session-sidebar="chat"\s+className="[^"]*\btop-0\b/);
    expect(drawer).not.toMatch(/data-session-sidebar="chat"\s+className="[^"]*\btop-4\b/);
  });

  test("navigation starts under title bar and icons use the softer text color", () => {
    const css = source("components/NavigationSidebar.css");
    expect(css).toMatch(/\.cd-navigation-scroll\s*\{[^}]*padding:\s*12px 12px 12px;/s);
    expect(css).toMatch(/\[data-nav-collapsed="true"\] \.cd-navigation-scroll\s*\{[^}]*padding:\s*12px 8px 12px;/s);
    expect(css).toMatch(/\.cd-navigation-link-icon\s*\{[^}]*color:\s*var\(--text-primary\);/s);
    expect(css).toMatch(/\.cd-navigation-link\[data-active="true"\] \.cd-navigation-link-icon\s*\{[^}]*color:\s*#fba918;/s);
  });

  test("collapsed navigation keeps group spacers and faint divider lines instead of dropping headings", () => {
    const app = source("App.tsx");
    const css = source("components/NavigationSidebar.css");
    const nav = app.slice(app.indexOf("function LeftRail("), app.indexOf("function TopStrip("));
    expect(nav).toContain('{group.heading && (');
    expect(nav).toContain('className="cd-navigation-section-heading" aria-hidden={collapsed}');
    expect(css).toMatch(/\[data-nav-collapsed="true"\] \.cd-navigation-section-heading\s*\{/);
    expect(css).toMatch(/\[data-nav-collapsed="true"\] \.cd-navigation-section-heading > span:first-child\s*\{\s*display:\s*none;/);
    expect(css).toMatch(/\[data-nav-collapsed="true"\] \.cd-navigation-heading-rule\s*\{[^}]*rgba\(223, 139, 39, \.35\)/s);
    expect(css).not.toContain('.cd-navigation-group:not(:first-child) { margin-top: 13px; }');
    expect(css).toMatch(/\[data-nav-collapsed="true"\] \.cd-navigation-link\s*\{[^}]*height:\s*45px;[^}]*min-height:\s*45px;/s);
  });

  test("expanded navigation labels use the same soft theme color as inactive icons", () => {
    const css = source("components/NavigationSidebar.css");
    expect(css).toMatch(/\.cd-navigation-link\s*\{[^}]*color:\s*var\(--text-primary\);/s);
    expect(css).toMatch(/\.cd-navigation-link:hover\s*\{[^}]*color:\s*var\(--text-primary\);/s);
    expect(css).toMatch(/\.cd-navigation-link\[data-active="true"\]\s*\{[^}]*color:\s*var\(--text-primary\);/s);
    expect(css).toMatch(/\.cd-navigation-link-icon\s*\{[^}]*color:\s*var\(--text-primary\);/s);
  });

  test("shows the mockup navigation groups and a working persisted collapse control", () => {
    const app = source("App.tsx");
    const css = source("components/NavigationSidebar.css");
    const nav = app.slice(app.indexOf("function LeftRail("), app.indexOf("function TopStrip("));
    for (const title of [
      "Dashboard", "Conversations", "Chat", "Sessions", "Operations", "Runtime Logs",
      "Build & Create", "Model Control Center", "Cave Workshop", "Cave Paintings",
    ]) {
      expect(app).toContain(title);
    }
    expect(nav).toContain("navGroups.map");
    expect(nav).toContain("cd-navigation-link-label");
    expect(nav).toContain("Collapse Navigation");
    expect(nav).toContain("Expand Navigation");
    expect(nav).toContain("onClick={onToggle}");
    expect(app).toContain("localStorage.setItem(NAV_COLLAPSED_KEY");
    expect(app).toContain("useState(initiallyCollapsedNavigation)");
    expect(css).toContain("width: var(--app-nav-width, 244px)");
    expect(css).toContain('[data-nav-collapsed="true"]');
  });

  test("all views and tool overlays follow one navigation-width variable", () => {
    const app = source("App.tsx");
    const related = [
      source("components/ModelControlCenter.tsx"),
      source("components/LogsWorkspace.tsx"),
      source("components/paintings/CaveWallView.tsx"),
      source("components/FlintGrantCard.tsx"),
    ];
    expect(app).toContain('"--app-nav-width": navigationCollapsed ? NAV_COLLAPSED_WIDTH : NAV_EXPANDED_WIDTH');
    expect(app).toContain("data-workstation-surface-region");
    expect(app).toContain("left-[var(--app-nav-width)]");
    expect(app).toContain('data-session-sidebar="chat"');
    expect(app).toContain("style={{ left: \"calc(var(--app-nav-width, 244px) + 32px)\"");
    expect(related.every((text) => text.includes("--app-nav-width"))).toBe(true);
    for (const file of [app, ...related]) {
      expect(file).not.toContain("left-[60px]");
      expect(file).not.toContain("left-[92px]");
    }
    expect(source("components/ModelControlCenter.tsx")).toContain("left-[var(--app-nav-width)]");
    expect(source("components/LogsWorkspace.tsx")).toContain("left-[calc(var(--app-nav-width)+32px)]");
  });
});
