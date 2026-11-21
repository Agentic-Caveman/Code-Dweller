import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { TransactionRecoveryBanner } from "./TransactionRecoveryBanner";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

const incident = (transactionId: string) => ({
  transactionId,
  status: "abandonedIrreversible",
  reason: "Interrupted removal",
  evidencePath: `quarantine/${transactionId}`,
  targetPaths: [],
  logEventId: `recovery-${transactionId}`,
});

let renderer: ReactTestRenderer;
const onOpenLogs = vi.fn();

async function mount() {
  await act(async () => {
    renderer = create(<TransactionRecoveryBanner onOpenLogs={onOpenLogs} />);
  });
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const saved = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => saved.get(key) ?? null,
    setItem: (key: string, value: string) => saved.set(key, value),
  });
  invoke.mockReset().mockResolvedValue([incident("old")]);
  onOpenLogs.mockClear();
});

afterEach(async () => {
  await act(async () => renderer?.unmount());
  vi.unstubAllGlobals();
});

test.each([
  ["closing the banner", { "aria-label": "Dismiss file recovery notice" }],
  ["opening Runtime Logs", { "data-open-transaction-runtime-logs": "true" }],
])("%s acknowledges only the displayed incidents across launches", async (_, button) => {
  await mount();
  await act(async () => renderer.root.findByProps(button).props.onClick());
  expect(renderer.toJSON()).toBeNull();
  await act(async () => renderer.unmount());

  await mount();
  expect(renderer.toJSON()).toBeNull();
  await act(async () => renderer.unmount());

  invoke.mockResolvedValue([incident("old"), incident("new")]);
  await mount();
  await act(async () => {
    renderer.root.findByProps({ "data-open-transaction-runtime-logs": "true" }).props.onClick();
  });
  expect(onOpenLogs).toHaveBeenLastCalledWith(["recovery-new"]);
});
