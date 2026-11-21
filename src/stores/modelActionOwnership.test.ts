import { beforeEach, describe, expect, mock, test } from "bun:test";

/**
 * A model action carries the session it belongs to, never a discovered default.
 *
 * `uiModelActionSessionId()` used to default to the module-scope chat store, so
 * a caller that never mentioned a session got whichever session that store held.
 * Once that store became the unowned pre-session instance, the same calls began
 * resolving to null — silently rebinding the process default instead of the
 * session the user was acting on.
 */
const statusCalls: (string | undefined)[] = [];
const activateCalls: (string | null | undefined)[] = [];
const autonomousCalls: (string | null)[] = [];
let resolveStaleStatus: ((value: { modelId: string; loaded: boolean }) => void) | null = null;

const actualInference = await import("../ipc/inference");
const actualAutonomous = await import("../ipc/autonomous");

mock.module("../ipc/inference", () => ({
  ...actualInference,
  inferenceGetStatus: async (sessionId?: string) => {
    statusCalls.push(sessionId);
    if (sessionId === "unbind-race") {
      return new Promise((resolve) => { resolveStaleStatus = resolve; });
    }
    return { modelId: `model-for-${sessionId ?? "unscoped"}` };
  },
  inferenceUnbindSessionModel: async (_sessionId: string) => ({ modelId: "", loaded: false }),
  inferenceActivateSubscriptionModel: async (
    _modelId: string,
    _role: unknown,
    _provider: unknown,
    sessionId: string | null | undefined,
  ) => {
    activateCalls.push(sessionId);
    return { modelId: "activated" };
  },
  inferenceClearRoute: async (sessionId: string | null | undefined) => {
    activateCalls.push(sessionId);
    return { modelId: "cleared" };
  },
}));

mock.module("../ipc/autonomous", () => ({
  ...actualAutonomous,
  autonomousGetState: async (sessionId: string | null) => {
    autonomousCalls.push(sessionId);
    return { enabled: false, fafo: false, mode: "ask" };
  },
}));

const { createChatHistoryStore, ensureUiModelActionSessionId, uiModelActionSessionId } = await import("./chatHistoryStore");
const { useActiveModelStore, activeModelForSession } = await import("./activeModelStore");

describe("model actions carry their owner", () => {
  beforeEach(() => {
    statusCalls.length = 0;
    activateCalls.length = 0;
    autonomousCalls.length = 0;
    resolveStaleStatus = null;
    useActiveModelStore.setState({ bySession: {} });
  });

  test("the owner helper reads the session's own state, with no default", () => {
    // It no longer has a zero-argument form; the owner must be supplied.
    expect(uiModelActionSessionId.length).toBe(1);
    expect(
      uiModelActionSessionId({ incognito: false, sessionId: "own-a", incognitoSessionId: null }),
    ).toBe("own-a");
    // An incognito session binds under its incognito id, not its stored id.
    expect(
      uiModelActionSessionId({ incognito: true, sessionId: "own-a", incognitoSessionId: "incog-a" }),
    ).toBe("incog-a");
  });

  test("a model action on a blank ordinary surface creates its durable owner first", async () => {
    const store = createChatHistoryStore();
    let ensureCalls = 0;
    store.setState({
      ensureSession: async () => {
        ensureCalls += 1;
        store.setState({ sessionId: "fresh-owner" });
        return "fresh-owner";
      },
    });

    expect(uiModelActionSessionId(store.getState())).toBeNull();
    expect(await ensureUiModelActionSessionId(store)).toBe("fresh-owner");
    expect(ensureCalls).toBe(1);
    expect(uiModelActionSessionId(store.getState())).toBe("fresh-owner");

    expect(await ensureUiModelActionSessionId(store)).toBe("fresh-owner");
    expect(ensureCalls).toBe(1);
  });

  test("MCC rejects a stale session owner instead of rebinding a different open chat", async () => {
    const { useSurfaceFocusStore, ensureFocusedModelActionSessionId } = await import("./surfaceFocusStore");
    const sessionA = createChatHistoryStore();
    const sessionB = createChatHistoryStore();
    sessionA.setState({ sessionId: "focus-a" });
    sessionB.setState({ sessionId: "focus-b" });
    const routing = useSurfaceFocusStore.getState();
    routing.setSurfaceSession("surface-1", "focus-a");
    routing.setSurfaceSession("surface-2", "focus-b");
    routing.focusSurface("surface-2");

    await expect(ensureFocusedModelActionSessionId(sessionA)).rejects.toThrow(
      "The focused session changed before model selection",
    );
    expect(await ensureFocusedModelActionSessionId(sessionB)).toBe("focus-b");
    routing.focusSurface("surface-1");
    const pending = ensureFocusedModelActionSessionId(sessionA);
    routing.focusSurface("surface-2");
    await expect(pending).rejects.toThrow("The focused session changed before model selection");
    useSurfaceFocusStore.setState({ focusedSurfaceId: null, sessionBySurface: {} });
  });

  test("MCC model selection uses the actual blank surface before its first send", async () => {
    const {
      ensureFocusedModelActionSessionId,
      releaseRenderedStore,
      trackRenderedStore,
      useSurfaceFocusStore,
    } = await import("./surfaceFocusStore");
    const blankSurfaceStore = createChatHistoryStore();
    blankSurfaceStore.setState({
      ensureSession: async () => {
        blankSurfaceStore.setState({ sessionId: "sess-new-blank-surface" });
        return "sess-new-blank-surface";
      },
    });
    const routing = useSurfaceFocusStore.getState();
    routing.setSurfaceSession("surface-1", null);
    routing.focusSurface("surface-1");
    trackRenderedStore("surface-1", blankSurfaceStore);

    expect(await ensureFocusedModelActionSessionId(blankSurfaceStore)).toBe("sess-new-blank-surface");
    expect(blankSurfaceStore.getState().sessionId).toBe("sess-new-blank-surface");
    releaseRenderedStore("surface-1");
    useSurfaceFocusStore.setState({ focusedSurfaceId: null, sessionBySurface: {} });
  });

  test("a refresh for A reads A and stores it under A", async () => {
    await useActiveModelStore.getState().refresh("model-a");
    await useActiveModelStore.getState().refresh("model-b");

    expect(statusCalls).toEqual(["model-a", "model-b"]);
    const state = useActiveModelStore.getState();
    expect(activeModelForSession(state, "model-a")?.modelId).toBe("model-for-model-a");
    expect(activeModelForSession(state, "model-b")?.modelId).toBe("model-for-model-b");
  });

  test("a pre-unbind status poll cannot restore the removed model after Unbind", async () => {
    const stalePoll = useActiveModelStore.getState().refresh("unbind-race");
    expect(resolveStaleStatus).not.toBeNull();
    const result = await useActiveModelStore.getState().unbind("unbind-race");
    expect(result?.loaded).toBe(false);
    resolveStaleStatus?.({ modelId: "old-local-model", loaded: true });
    await stalePoll;
    const selected = activeModelForSession(useActiveModelStore.getState(), "unbind-race");
    expect(selected?.loaded).toBe(false);
    expect(selected?.modelId).toBe("");
  });

  test("A's binding is not disturbed by an action in B", async () => {
    await useActiveModelStore.getState().refresh("keep-a");
    const before = activeModelForSession(useActiveModelStore.getState(), "keep-a");

    await useActiveModelStore.getState().activateSubscriptionModel("some-model", "keep-b");

    expect(activateCalls).toEqual(["keep-b"]);
    expect(activeModelForSession(useActiveModelStore.getState(), "keep-a")).toBe(before);
  });

  test("null is the explicit unscoped action, not a discovered session", async () => {
    await useActiveModelStore.getState().refresh(null);
    // It asked the backend with no session rather than silently picking one.
    expect(statusCalls).toEqual([undefined]);
    expect(activeModelForSession(useActiveModelStore.getState(), null)?.modelId).toBe(
      "model-for-unscoped",
    );
  });

  test("clearing a route names the session it clears", async () => {
    await useActiveModelStore.getState().clearRoute("clear-a");
    expect(activateCalls).toEqual(["clear-a"]);
  });

  test("autonomous mode loads for the session it is asked about", async () => {
    const { useAutonomousModeStore } = await import("./autonomousModeStore");
    await useAutonomousModeStore.getState().load("auto-a");
    await useAutonomousModeStore.getState().load("auto-b");
    expect(autonomousCalls).toEqual(["auto-a", "auto-b"]);
  });
});
