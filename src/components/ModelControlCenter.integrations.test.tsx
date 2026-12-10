import { act, createElement } from "react";
import TestRenderer from "react-test-renderer";
import { expect, mock, test } from "bun:test";
import type { ChatHistoryStoreHook } from "../stores/chatHistoryStore";

mock.module("@tauri-apps/api/event", () => ({
  TauriEvent: {},
  emit: async () => undefined,
  emitTo: async () => undefined,
  listen: async () => () => undefined,
  once: async () => () => undefined,
}));

const { IntegrationSectionContent, PlacementRecoveryDialog, RecommendedMinimumControl, requestMccLoadCancellation } = await import("./ModelControlCenter");
const { Dropdown } = await import("./ui/Dropdown");
const { useExtensionsStore } = await import("../stores/extensionsStore");

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

test("MCC cancellation follows its dispatch identity across registration and selection changes", async () => {
  const old = { id: "old-operation", cancelled: false, dispatched: true, settled: false };
  const next = { id: "new-operation", cancelled: false, dispatched: true, settled: false };
  let current = old;
  const calls: string[] = [];
  await requestMccLoadCancellation(old, () => current, async id => {
    calls.push(id);
    return calls.length === 2;
  });
  expect(calls).toEqual(["old-operation", "old-operation"]);
  expect(old.cancelled).toBe(true);
  const stale = { id: "stale-operation", cancelled: false, dispatched: true, settled: false };
  current = stale;
  await requestMccLoadCancellation(stale, () => current, async id => {
    calls.push(id);
    current = next;
    return false;
  });
  expect(calls).toEqual(["old-operation", "old-operation", "stale-operation"]);
  expect(next.cancelled).toBe(false);
});

test("MCC cancellation before dispatch does not invoke the backend", async () => {
  const operation = { id: "not-dispatched", cancelled: false, dispatched: false, settled: false };
  const cancel = mock(async (_id: string) => true);
  await requestMccLoadCancellation(operation, () => operation, cancel);
  expect(operation.cancelled).toBe(true);
  expect(cancel).not.toHaveBeenCalled();
});

test("Integrations mounts ExtensionsPanel under the focused session provider", async () => {
  const state = { incognito: false, sessionId: "focused-session-42", incognitoSessionId: null };
  const sessionStore = Object.assign(
    (selector: (current: typeof state) => unknown) => selector(state),
    { getState: () => state, subscribe: () => () => undefined },
  ) as unknown as ChatHistoryStoreHook;
  const snapshot = {
    registryRevision: 1,
    entries: [],
    plugins: {
      "session-plugin": {
        manifest: {
          schemaVersion: 1,
          id: "session-plugin",
          version: "1.0.0",
          description: "Session scoped plugin",
          skills: "skills",
          commands: null,
          hooks: null,
          mcpServers: null,
          agents: null,
          alwaysOn: { skill: "focus", defaultEnabled: false, scope: "session" },
        },
        sourceUri: "C:\\plugins\\session-plugin",
        sourceRevision: null,
        digest: "a".repeat(64),
        enabled: false,
        diagnostics: [],
      },
    },
    alwaysOn: {},
  };
  useExtensionsStore.setState({ snapshot });
  let renderer!: TestRenderer.ReactTestRenderer;

  await act(async () => {
    renderer = TestRenderer.create(createElement(IntegrationSectionContent, {
      activeSection: "extensions",
      sessionStore,
    }));
  });

  expect(renderer.root.findByProps({ "data-extensions-management-section": true })).toBeDefined();
  expect(renderer.root.findByProps({ "aria-label": "Always-on for session-plugin in this session" }).props.checked).toBe(false);
  await act(async () => renderer.unmount());
});

test("placement recovery keeps RAM opt-in, exposes mmap, and applies edits only on confirmation", async () => {
  const previousDocument = Object.getOwnPropertyDescriptor(globalThis, "document");
  Object.defineProperty(globalThis, "document", { configurable: true, value: {
    addEventListener() {}, removeEventListener() {},
  }});
  const updates: unknown[] = [];
  let renderer: TestRenderer.ReactTestRenderer | undefined;
  try {
    await act(async () => {
      renderer = TestRenderer.create(createElement(PlacementRecoveryDialog, {
        modelName: "Inkling",
        profile: { gpuLayersMode: "adaptive", kvMode: "reserved", parallel: 4,
          contextPerSlot: 65536, ctxSize: 262144, cacheTypeK: "f16", cacheTypeV: "f16", adaptiveRamOffload: false, adaptiveRamMode: "aggressive" },
        failureStatus: "no_feasible_placement",
        nearMiss: { split: [15,10], deficitBytes: 1200*1048576,
          availableBytes: 24000*1048576, weightBound: true,
          devices: [{ device: 0, requiredBytes: 16200*1048576, availableBytes: 15000*1048576, deficitBytes: 1200*1048576 }] },
        onClose: () => undefined,
        onApply: async patch => { updates.push(patch); },
      }));
    });
    const root = renderer!.root;
    const evidenceText = JSON.stringify(renderer!.toJSON());
    expect(evidenceText).toContain("at least 1,200 MiB short");
    expect(evidenceText).toContain("Model weight requirement");
    expect(evidenceText).toContain("CUDA");
    expect(evidenceText).toContain("16,200 MiB");
    expect(evidenceText).toContain("15,000 MiB");
    expect(evidenceText).not.toContain("(PCI ");
    const dropdowns = root.findAllByType(Dropdown);
    expect(dropdowns.map(node => node.props.ariaLabel)).toEqual(["K Cache", "V Cache"]);
    expect(root.findByProps({ "aria-label": "Offload to RAM" }).props.checked).toBe(false);
    expect(root.findByProps({ "aria-label": "Context window slider" }).props.max).toBe(65536);
    await act(async () => {
      dropdowns[0].props.onChange("q8_0");
      dropdowns[1].props.onChange("q8_0");
      root.findByProps({ "aria-label": "Context window slider" }).props.onChange({currentTarget:{value:"32768"}});
      root.findByProps({ "aria-label": "Use mmap for model weights" }).props.onChange({currentTarget:{checked:false}});
      root.findByProps({ "aria-label": "Offload to RAM" }).props.onChange({currentTarget:{checked:true}});
    });
    const policy = root.findAllByType(Dropdown).find(node => node.props.ariaLabel === "RAM offload policy");
    expect(policy).toBeDefined();
    await act(async () => policy!.props.onChange("balanced"));
    expect(updates).toEqual([]);
    const confirm = root.findAllByType("button").find(node => node.props.children === "Recalibrate");
    expect(confirm).toBeDefined();
    await act(async () => confirm!.props.onClick());
    expect(updates).toEqual([{ cacheTypeK:"q8_0", cacheTypeV:"q8_0", contextPerSlot:32768, contextMode:"custom", adaptiveRamOffload:true, adaptiveRamMode:"balanced", mmap:false }]);
  } finally {
    if (renderer) await act(async () => renderer!.unmount());
    if (previousDocument) Object.defineProperty(globalThis, "document", previousDocument);
    else Reflect.deleteProperty(globalThis, "document");
  }
});

test("actual allocation recovery identifies constrained PCI devices and preserves full-GPU recovery", async () => {
  const previousDocument = Object.getOwnPropertyDescriptor(globalThis, "document");
  Object.defineProperty(globalThis, "document", { configurable: true, value: {
    addEventListener() {}, removeEventListener() {},
  }});
  const updates: unknown[] = [];
  let renderer: TestRenderer.ReactTestRenderer | undefined;
  try {
    await act(async () => {
      renderer = TestRenderer.create(createElement(PlacementRecoveryDialog, {
        modelName: "Qwen MTP",
        profile: { gpuLayersMode: "adaptive", kvMode: "unified", ctxSize: 8192,
          cacheTypeK: "q8_0", cacheTypeV: "q8_0", adaptiveRamOffload: false, mmap: true },
        failureStatus: "no_feasible_placement",
        nearMiss: { split: [64,2], deficitBytes: Math.floor(118.435*1048576),
          availableBytes: (15037+1062)*1048576, weightBound: false, actualAllocationBound: true,
          devices: [{ device: 0, pci: [0,1,0,0], requiredBytes: 10000*1048576,
            availableBytes: 15037*1048576, deficitBytes: 0 },
            { device: 1, pci: [0,17,0,0], requiredBytes: Math.floor(1181.435*1048576),
            availableBytes: 1062*1048576, deficitBytes: Math.floor(118.435*1048576) }] },
        onClose: () => undefined,
        onApply: async patch => { updates.push(patch); },
      }));
    });
    const root = renderer!.root;
    const evidenceText = JSON.stringify(renderer!.toJSON());
    expect(evidenceText).toContain("at least 118 MiB short");
    expect(evidenceText).not.toContain("at least 119 MiB short");
    expect(evidenceText).not.toContain("estimated to be");
    expect(evidenceText).toContain("Observed allocation lower bound");
    expect(evidenceText).toContain("PCI 0000:11:00.0");
    const deviceRows = root.findAllByProps({ "data-placement-recovery-device": 1 });
    expect(deviceRows).toHaveLength(1);
    expect(JSON.stringify(deviceRows[0].props.children.map((child: unknown) => typeof child === "object" ? null : child))).toContain("1,181 MiB");
    expect(evidenceText).toContain("1,062 MiB");
    expect(root.findAllByProps({ "data-placement-recovery-device": 0 })).toHaveLength(0);
    expect(root.findByProps({ "aria-label": "Offload to RAM" }).props.checked).toBe(false);
    const confirm = () => root.findAllByType("button").find(node => node.props.children === "Recalibrate")!;
    expect(confirm().props.disabled).toBe(true);
    await act(async () => {
      root.findAllByType(Dropdown)[0].props.onChange("q5_1");
      root.findByProps({ "aria-label": "Context window slider" }).props.onChange({currentTarget:{value:"4096"}});
    });
    expect(updates).toEqual([]);
    expect(confirm().props.disabled).toBe(false);
    await act(async () => confirm().props.onClick());
    expect(updates).toEqual([{cacheTypeK:"q5_1",cacheTypeV:"q8_0",ctxSize:4096,contextMode:"custom",adaptiveRamOffload:false,adaptiveRamMode:"off",mmap:true}]);
  } finally {
    if (renderer) await act(async () => renderer!.unmount());
    if (previousDocument) Object.defineProperty(globalThis, "document", previousDocument);
    else Reflect.deleteProperty(globalThis, "document");
  }
});


test("unresolved calibration offers recovery without inventing a VRAM deficit", async () => {
  const previousDocument = Object.getOwnPropertyDescriptor(globalThis, "document");
  Object.defineProperty(globalThis, "document", { configurable: true, value: {
    addEventListener() {}, removeEventListener() {},
  }});
  const updates: unknown[] = [];
  let renderer: TestRenderer.ReactTestRenderer | undefined;
  try {
    await act(async () => {
      renderer = TestRenderer.create(createElement(PlacementRecoveryDialog, {
        modelName: "Qwen4 MTP",
        profile: { gpuLayersMode: "adaptive", kvMode: "unified", ctxSize: 59904,
          cacheTypeK: "q8_0", cacheTypeV: "q8_0", adaptiveRamOffload: false, mmap: false },
        failureStatus: "calibration_failed",
        failureDetail: "Full-GPU feasibility is unresolved; insufficient capacity is not proven",
        nearMiss: null,
        onClose: () => undefined,
        onApply: async patch => { updates.push(patch); },
      }));
    });
    const root = renderer!.root;
    const rendered = JSON.stringify(renderer!.toJSON());
    expect(rendered).toContain("insufficient capacity is not proven");
    expect(rendered).toContain("A VRAM shortfall has not been quantified");
    expect(rendered).not.toContain("short of available VRAM");
    expect(root.findAllByProps({ "data-placement-recovery-devices": true })).toHaveLength(0);
    expect(root.findByProps({ "aria-label": "Offload to RAM" }).props.checked).toBe(false);
    const confirm = () => root.findAllByType("button").find(node => node.props.children === "Recalibrate")!;
    expect(confirm().props.disabled).toBe(true);
    await act(async () => {
      root.findAllByType(Dropdown)[0].props.onChange("q5_1");
      root.findByProps({ "aria-label": "Context window slider" }).props.onChange({currentTarget:{value:"32768"}});
    });
    expect(updates).toEqual([]);
    await act(async () => confirm().props.onClick());
    expect(updates).toEqual([{cacheTypeK:"q5_1",cacheTypeV:"q8_0",ctxSize:32768,contextMode:"custom",adaptiveRamOffload:false,adaptiveRamMode:"off",mmap:false}]);
  } finally {
    if (renderer) await act(async () => renderer!.unmount());
    if (previousDocument) Object.defineProperty(globalThis, "document", previousDocument);
    else Reflect.deleteProperty(globalThis, "document");
  }
});

test("Recommended minimum is optional and never rounds down an explicit token floor", async () => {
  const changes: (number | null)[] = [];
  let rendered: TestRenderer.ReactTestRenderer;
  await act(async () => { rendered = TestRenderer.create(createElement(RecommendedMinimumControl, { value: null, perSlot: false, onChange: value => changes.push(value) })); });
  const input = rendered!.root.findByProps({ "data-recommended-min-context": true });
  expect(input.props.placeholder).toBe("Automatic");
  await act(async () => input.props.onChange({ currentTarget: { value: "32769" } }));
  await act(async () => input.props.onChange({ currentTarget: { value: "" } }));
  expect(changes).toEqual([32769, null]);
  await act(async () => rendered!.unmount());
});
