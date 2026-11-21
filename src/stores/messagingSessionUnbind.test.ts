import { beforeEach, describe, expect, test, vi } from "vitest";
import {
  messagingDisconnectBridge, messagingGetState, messagingUnbindSession,
  type MessagingState,
} from "../ipc/messaging";
import { useMessagingStore } from "./messagingStore";

vi.mock("../ipc/messaging", async (importOriginal) => ({
  ...await importOriginal<typeof import("../ipc/messaging")>(),
  messagingGetState: vi.fn(),
  messagingUnbindSession: vi.fn(),
  messagingDisconnectBridge: vi.fn(),
}));

const read = vi.mocked(messagingGetState);
const unlink = vi.mocked(messagingUnbindSession);
const logout = vi.mocked(messagingDisconnectBridge);
const sessionBindings = [
  { bridge: "telegram" as const, sessionId: "session-a", revision: 1 },
  { bridge: "discord" as const, sessionId: "session-b", revision: 2 },
];
const accountState = {
  sessionBindings,
  bridges: [{ id: "telegram", connected: true, account: "bot", allowlist: ["123"] }],
} as MessagingState;

beforeEach(() => {
  read.mockReset();
  unlink.mockReset().mockResolvedValue([sessionBindings[1]]);
  logout.mockReset();
  useMessagingStore.setState({
    state: accountState,
    bridges: accountState.bridges,
    hydrated: true,
    lastRefreshAt: 0,
    error: null,
  });
});

describe("session-only messaging unbind", () => {
  test("preserves connected account and other session when unlinking one bridge", async () => {
    read.mockResolvedValue({ ...accountState, sessionBindings: [sessionBindings[1]] });
    await useMessagingStore.getState().unbindSession("telegram", "session-a");
    expect(unlink).toHaveBeenCalledExactlyOnceWith("telegram", "session-a");
    expect(logout).not.toHaveBeenCalled();
    expect(useMessagingStore.getState().state?.sessionBindings).toEqual([sessionBindings[1]]);
    expect(useMessagingStore.getState().state?.bridges[0].connected).toBe(true);
    expect(useMessagingStore.getState().state?.bridges[0].allowlist).toEqual(["123"]);
  });

  test("in-flight stale state cannot restore a disconnected session tag", async () => {
    let resolvePoll!: (value: MessagingState) => void;
    read.mockImplementation(() => new Promise<MessagingState>((resolve) => { resolvePoll = resolve; }));
    const stalePoll = useMessagingStore.getState().refresh({ force: true });
    await useMessagingStore.getState().unbindSession("telegram", "session-a");
    resolvePoll(accountState);
    await stalePoll;
    expect(useMessagingStore.getState().state?.sessionBindings).toEqual([sessionBindings[1]]);
  });

  test("a rejected unbind leaves account and session bindings unchanged", async () => {
    unlink.mockRejectedValueOnce(new Error("Bridge moved to another session"));
    await expect(useMessagingStore.getState().unbindSession("telegram", "session-a"))
      .rejects.toThrow("Bridge moved to another session");
    expect(useMessagingStore.getState().state?.sessionBindings).toEqual(sessionBindings);
    expect(logout).not.toHaveBeenCalled();
  });
});
