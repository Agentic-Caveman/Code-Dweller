import TestRenderer, { act } from "react-test-renderer";
import { beforeEach, describe, expect, test, vi } from "vitest";
import type { AppPreferences } from "../ipc/boot";
import { invoke } from "../diagnostics/transitionInstrumentation";
import { flintCapabilityInitialize, flintCapabilityScan } from "../ipc/flint";
import { usePreferencesStore } from "../stores/preferencesStore";
import { FirstRunFlow } from "./FirstRunFlow";

vi.mock("../ipc/flint", () => ({
  flintCapabilityScan: vi.fn(),
  flintCapabilityInitialize: vi.fn(),
}));
vi.mock("../diagnostics/transitionInstrumentation", () => ({ invoke: vi.fn() }));

const scan = vi.mocked(flintCapabilityScan);
const initialize = vi.mocked(flintCapabilityInitialize);
const pickExecutable = vi.mocked(invoke);
const complete = vi.fn();

async function mount() {
  let renderer!: TestRenderer.ReactTestRenderer;
  await act(async () => { renderer = TestRenderer.create(<FirstRunFlow />); });
  return renderer;
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  scan.mockReset().mockResolvedValue([]);
  initialize.mockReset().mockResolvedValue(undefined as never);
  pickExecutable.mockReset();
  complete.mockReset().mockResolvedValue({} as AppPreferences);
  usePreferencesStore.setState({
    loaded: true,
    preferences: { firstRun: true, agentName: "Agent", userName: "User" } as AppPreferences,
    completeFirstRun: complete,
  });
});

describe("First Run onboarding", () => {
  test("shows the real icon, wordmark, cave artwork and all four feature cards, without redundant welcome copy", async () => {
    const renderer = await mount();
    expect(renderer.root.findByProps({ "data-first-run-step": "welcome" })).toBeDefined();
    expect(renderer.root.findAllByProps({ src: "/code-dweller-cave-icon.png" })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ src: "/code-dweller-wordmark.png" })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ className: "first-run-cave-scene" })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ className: "first-run-feature" })).toHaveLength(4);
    expect(renderer.root.findByProps({ id: "first-run-heading" }).props.children).toBe("Welcome");
    expect(scan).not.toHaveBeenCalled();
    expect(initialize).not.toHaveBeenCalled();
    await act(async () => renderer.unmount());
  });

  test("discovers programs automatically but persists only explicitly selected approvals", async () => {
    scan.mockResolvedValue([{ command: "git", executable: "C:\\Git\\git.exe", candidates: ["C:\\Git\\git.exe"] }]);
    const renderer = await mount();
    await act(async () => {
      renderer.root.findByProps({ "data-first-run-continue": true }).props.onClick();
    });
    expect(scan).toHaveBeenCalledTimes(1);
    expect(renderer.root.findByProps({ "data-first-run-step": "programs" })).toBeDefined();
    expect(renderer.root.findAllByProps({ className: "first-run-cave-scene" })).toHaveLength(0);
    expect(renderer.root.findByProps({ "data-first-run-program-selected": "git" }).props.checked).toBe(false);
    expect(initialize).not.toHaveBeenCalled();
    await act(async () => {
      renderer.root.findByProps({ "data-first-run-program-selected": "git" }).props.onChange();
    });
    expect(renderer.root.findByProps({ "data-first-run-program-selected": "git" }).props.checked).toBe(true);
    await act(async () => {
      renderer.root.findByProps({ "data-first-run-program-confirm": true }).props.onClick();
    });
    expect(initialize).toHaveBeenCalledWith([{ command: "git", executable: "C:\\Git\\git.exe", source: "automatic" }]);
    expect(complete).toHaveBeenCalledTimes(1);
    expect(initialize.mock.invocationCallOrder[0]).toBeLessThan(complete.mock.invocationCallOrder[0]);
    await act(async () => renderer.unmount());
  });

  test("switches a detected Python executable without reading currentTarget after dispatch", async () => {
    const python310 = "C:\\AI\\apps\\Python310\\python.exe";
    const python313 = "C:\\Users\\sampleuser\\AppData\\Local\\Programs\\Python\\Python313\\python.exe";
    scan.mockResolvedValue([{ command: "python", executable: python310, candidates: [python310, python313] }]);
    const renderer = await mount();
    await act(async () => renderer.root.findByProps({ "data-first-run-continue": true }).props.onClick());
    const select = renderer.root.findByProps({ "data-first-run-program-candidate": "python" });
    expect(select.props.value).toBe(python310);

    // React only guarantees currentTarget while dispatching the event.
    // A functional state updater may run after that property becomes null.
    const event: { currentTarget: { value: string } | null } = { currentTarget: { value: python313 } };
    await act(async () => {
      select.props.onChange(event);
      event.currentTarget = null;
    });
    expect(renderer.root.findByProps({ "data-first-run-program-candidate": "python" }).props.value).toBe(python313);
    await act(async () => renderer.root.findByProps({ "data-first-run-program-selected": "python" }).props.onChange());
    await act(async () => renderer.root.findByProps({ "data-first-run-program-confirm": true }).props.onClick());
    expect(initialize).toHaveBeenCalledWith([{ command: "python", executable: python313, source: "automatic" }]);
    await act(async () => renderer.unmount());
  });

  test("can skip all external approvals from welcome without requiring a scan", async () => {
    const renderer = await mount();
    await act(async () => renderer.root.findByProps({ "data-first-run-skip": true }).props.onClick());
    expect(scan).not.toHaveBeenCalled();
    expect(initialize).toHaveBeenCalledWith([]);
    expect(complete).toHaveBeenCalledTimes(1);
    await act(async () => renderer.unmount());
  });

  test("manual executable selection is still available and persists the manual source", async () => {
    pickExecutable.mockResolvedValue("C:\\tools\\bun.exe");
    const renderer = await mount();
    await act(async () => renderer.root.findByProps({ "data-first-run-continue": true }).props.onClick());
    expect(renderer.root.findByProps({ className: "first-run-security-note" }).children.join(" ")).toContain("If an approved program is later removed, moved, or changed");
    await act(async () => renderer.root.findByProps({ "data-first-run-program-manual": true }).props.onClick());
    await act(async () => renderer.root.findByProps({ "data-first-run-program-browse": "bun" }).props.onClick());
    expect(pickExecutable).toHaveBeenCalledWith("plugin:dialog|open", expect.objectContaining({
      options: expect.objectContaining({ directory: false, multiple: false }),
    }));
    expect(renderer.root.findByProps({ "data-first-run-program-selected": "bun" }).props.checked).toBe(true);
    await act(async () => renderer.root.findByProps({ "data-first-run-program-confirm": true }).props.onClick());
    expect(initialize).toHaveBeenCalledWith([{ command: "bun", executable: "C:\\tools\\bun.exe", source: "manual" }]);
    await act(async () => renderer.unmount());
  });

  test("allows an empty scan to finish with no external approvals", async () => {
    const renderer = await mount();
    await act(async () => renderer.root.findByProps({ "data-first-run-continue": true }).props.onClick());
    expect(scan).toHaveBeenCalledTimes(1);
    await act(async () => renderer.root.findByProps({ "data-first-run-program-confirm": true }).props.onClick());
    expect(initialize).toHaveBeenCalledWith([]);
    expect(complete).toHaveBeenCalledTimes(1);
    await act(async () => renderer.unmount());
  });
});
