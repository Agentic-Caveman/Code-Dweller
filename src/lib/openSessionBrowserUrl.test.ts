import { beforeEach, describe, expect, it, vi } from "vitest";
import { openUrlInSessionBrowser } from "./openSessionBrowserUrl";

const { openPanelDocked, browserPaneState, browserPaneNavigate, browserPaneNewTab } = vi.hoisted(() => ({
  openPanelDocked: vi.fn(),
  browserPaneState: vi.fn(),
  browserPaneNavigate: vi.fn(),
  browserPaneNewTab: vi.fn(),
}));

vi.mock("../panels/panelController", () => ({ openPanelDocked }));
vi.mock("../ipc/browserPane", () => ({ browserPaneState, browserPaneNavigate, browserPaneNewTab }));

describe("opening answer links inside the session Browser", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    openPanelDocked.mockResolvedValue(undefined);
    browserPaneNavigate.mockResolvedValue(undefined);
    browserPaneNewTab.mockResolvedValue(undefined);
  });

  it("docks the same session Browser and navigates its active tab", async () => {
    browserPaneState.mockResolvedValue({
      tabs: [{ id: 1, active: false }, { id: 4, active: true }],
    });
    await openUrlInSessionBrowser("https://centralparknyc.org/", "session-a");
    expect(openPanelDocked).toHaveBeenCalledWith("browser", "session-a");
    expect(browserPaneState).toHaveBeenCalledWith("session-a");
    expect(browserPaneNavigate).toHaveBeenCalledWith("session-a", 4, "https://centralparknyc.org/");
    expect(browserPaneNewTab).not.toHaveBeenCalled();
  });

  it("creates a Browser tab when none exists", async () => {
    browserPaneState.mockResolvedValue({ tabs: [] });
    await openUrlInSessionBrowser("https://example.com/route", "session-b");
    expect(browserPaneNewTab).toHaveBeenCalledWith("session-b", "https://example.com/route");
    expect(browserPaneNavigate).not.toHaveBeenCalled();
  });
});
