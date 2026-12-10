import { beforeEach, describe, expect, mock, test } from "bun:test";

/**
 * The dangerous transitions: creating, deleting and navigating between
 * sessions, and the routing lifetime around them.
 *
 * Everything here was green under the previous suite while being broken in
 * production, because nothing drove these paths.
 */
const deleted: string[] = [];
const forgottenAccounting: Array<string | null> = [];
const adoptedWorkspaceCalls: Array<{ path: string; sessionId: string | null }> = [];
const adoptedPolicyCalls: Array<{ policy: string; sessionId: string | null }> = [];
const justChattingCalls: string[] = [];
let cancelSucceeds = false;
let unreadFetches = 0;
const stoppedSessions = new Set<string>();
const terminalProviderSessions = new Set<string>();
const freshUserSendPreflights: string[] = [];
const bindingRestoreGates = new Map<string, { promise: Promise<void>; started: () => void }>();

const actualSessions = await import("../ipc/sessions");
mock.module("../ipc/sessions", () => ({
  ...actualSessions,
  loadSession: async (sessionId: string) => ({
    sessionId,
    revision: 1,
    mainAgentOrdinal: 77,
    mainAgentDisplayName: "CAVEMAN 77",
    title: `title-${sessionId}`,
    messages: [
      { id: `${sessionId}-m1`, role: "user", content: `hello ${sessionId}`, status: "ready", createdAt: 1 },
    ],
    workspaceRoot: `E:/${sessionId}`,
    interactionMode: "caveman",
    editPolicy: "ledger",
  }),
  createSession: async () => {
    const sessionId = `created-${created++}`;
    const mainAgentOrdinal = 900 + created;
    return {
      sessionId,
      revision: 1,
      mainAgentOrdinal,
      mainAgentDisplayName: `CAVEMAN ${mainAgentOrdinal}`,
      title: "",
      messages: [],
      workspaceRoot: null,
      interactionMode: "caveman",
      editPolicy: "ledger",
    };
  },
  deleteSession: async (sessionId: string) => {
    deleted.push(sessionId);
    return { deleted: true };
  },
  deleteAllSessions: async () => ({ deleted: 2 }),
  discardEmptySession: async () => false,
  listSessions: async () => [],
}));

// The delete path also pokes accounting and the hint service. Neither is what
// these cases are about, and both reject without a Tauri runtime.
const actualInferenceIpc = await import("../ipc/inference");
mock.module("../ipc/inference", () => ({
  ...actualInferenceIpc,
  inferenceRestoreSessionBindings: async (sessionId: string) => {
    const gate = bindingRestoreGates.get(sessionId);
    if (gate) {
      gate.started();
      await gate.promise;
    }
    return undefined;
  },
  inferenceForgetSessionAccounting: async (sessionId: string | null) => {
    forgottenAccounting.push(sessionId);
  },
  inferenceRebaseTokenCounter: async () => undefined,
  inferenceCancel: async () => cancelSucceeds,
}));

const actualCodeMode = await import("../ipc/codeMode");
mock.module("../ipc/codeMode", () => ({
  ...actualCodeMode,
  codeModeSetWorkspaceRoot: async (path: string, sessionId?: string | null) => {
    adoptedWorkspaceCalls.push({ path, sessionId: sessionId ?? null });
    return { root: path, dialogAvailable: true };
  },
  codeModeGetWorkspaceRoot: async () => ({ root: "E:/persisted-project", dialogAvailable: true }),
  codeModeClearWorkspaceRoot: async () => { throw new Error("hydration must not clear selection"); },
  codeModeSelectJustChatting: async (sessionId: string) => {
    justChattingCalls.push(sessionId);
    return { root: null, dialogAvailable: true };
  },
  codeModeSetEditPolicy: async (policy: string, sessionId?: string | null) => {
    adoptedPolicyCalls.push({ policy, sessionId: sessionId ?? null });
    return policy;
  },
}));



const actualPlanGate = await import("../ipc/planGate");
mock.module("../ipc/planGate", () => ({ ...actualPlanGate, plansForSession: async () => [] }));

const actualSessionIpc = await import("../ipc/sessions");
mock.module("../ipc/sessions", () => ({
  ...actualSessionIpc,
  sessionExecutionStop: async (sessionId: string, _target?: string, inferenceOnly?: boolean) => {
    expect(inferenceOnly).toBe(true);
    if (cancelSucceeds) stoppedSessions.add(sessionId);
    return { sessionId, stopped: cancelSucceeds, cancelledRequests: cancelSucceeds ? 1 : 0, undeliverable: 0 };
  },
  sessionExecutionResume: async (sessionId: string) => {
    if (terminalProviderSessions.has(sessionId)) {
      throw new Error("The provider's terminal failure requires loading a different model; /resume cannot retry it.");
    }
    const resumed = stoppedSessions.delete(sessionId);
    return { sessionId, resumed };
  },
  sessionExecutionResumeForUserSend: async (sessionId: string) => {
    freshUserSendPreflights.push(sessionId);
    const resumed = stoppedSessions.delete(sessionId);
    return { sessionId, resumed };
  },
  sessionAutoResumeAllowed: async (sessionId: string) => !stoppedSessions.has(sessionId),
  fetchUnreadInput: async () => {
    unreadFetches += 1;
    return [];
  },
}));

let created = 0;

const {
  blankChatSessionState,
  canRedriveInboxAfterStream,
  chatHistoryStoreForSessionId,
  createChatHistoryStore,
  findChatHistoryStore,
  openSessionStore,
  registeredSessionIds,
  resetChatHistoryRegistryForTests,
  subscribeToChatHistoryRegistry,
  allChatHistoryStores,
} = await import("./chatHistoryStore");
const { __resetIncognitoSessionsForTests } = await import("../lib/incognitoSession");
const {
  allLiveChatHistoryStores,
  findLiveChatHistoryStore,
  focusedSessionId,
  releaseRenderedStore,
  subscribeToLiveChatHistoryStores,
  trackRenderedStore,
  useSurfaceFocusStore,
} = await import("./surfaceFocusStore");
const {
  assertCanCreateOrdinarySessionFromSurface,
  createSessionInFocusedSurface,
  deleteAllSessionsFromCatalog,
  deleteSessionFromCatalog,
  openSessionInFocusedSurface,
} = await import("./sessionCatalog");
const { forgetSessionEverywhere } = await import("./sessionTeardown");
const { useSessionUiStore } = await import("./sessionUiStore");
const { useLiveGenerationMetricsStore } = await import("./liveGenerationMetricsStore");
const { useSessionRuntimeStore } = await import("./sessionRuntimeStore");
const { useSessionAttentionStore } = await import("./sessionAttentionStore");
const {
  adoptBlankCodeModeStore,
  ensureWorkspaceSelectionOwner,
  codeModeStoreForSessionId,
  createCodeModeStore,
  findCodeModeStore,
  forgetCodeModeSession,
} = await import("./codeModeStore");
const { chatStoreForEvent } = await import("./toolTimelineStore");

// Deleting a session fires a UI hint. That is not what these cases assert and
// it needs a backend, so it is neutralised rather than shaped.
useSessionUiStore.setState({ triggerHint: async () => false });

describe("one store can never hold two sessions", () => {
  beforeEach(() => {
    bindingRestoreGates.clear();
    resetChatHistoryRegistryForTests();
    __resetIncognitoSessionsForTests();
    useSurfaceFocusStore.setState({ sessionBySurface: {}, focusedSurfaceId: null });
  });

  test("large paste opened in the left pane stays in that session, not its neighboring pane", async () => {
    const left = await openSessionStore("smart-paste-left");
    const middle = await openSessionStore("smart-paste-middle");
    const pasted = "This is context for the left pane only. ".repeat(100);
    expect(left.getState().receiveSmartPaste(pasted, "native")).toBe(true);
    expect(left.getState().smartPasteModal?.text).toBe(pasted);
    expect(middle.getState().smartPasteModal).toBeNull();
    expect(left.getState().acceptSmartPaste()).toBe(pasted);
    expect(left.getState().smartPasteModal).toBeNull();
    expect(middle.getState().smartPasteAttachments).toHaveLength(0);
  });

  test("a store bound to A refuses to become B", async () => {
    const storeA = await openSessionStore("bind-a");
    // The reverse of the registry invariant: not two stores for one session,
    // but one store for two sessions.
    expect(() => storeA.setState({ sessionId: "bind-b" })).toThrow(/already belongs to session bind-a/);
    expect(storeA.getState().sessionId).toBe("bind-a");
    expect(findChatHistoryStore("bind-a")).toBe(storeA);
    expect(findChatHistoryStore("bind-b")).toBeNull();
  });

  test("a reserved blank store cannot mint a foreign session through ensureSession", async () => {
    const reserved = chatHistoryStoreForSessionId("reserved-ensure-a");
    const createdBefore = created;

    await expect(reserved.getState().ensureSession()).rejects.toThrow(/reserved for session reserved-ensure-a/);

    expect(created).toBe(createdBefore);
    expect(reserved.getState().sessionId).toBeNull();
    expect(findChatHistoryStore("reserved-ensure-a")).toBe(reserved);
  });

  test("a new blank store registers the session created by its internal ensureSession path", async () => {
    const blank = createChatHistoryStore();

    const sessionId = await blank.getState().ensureSession();

    expect(blank.getState().sessionId).toBe(sessionId);
    expect(findChatHistoryStore(sessionId)).toBe(blank);
    expect(registeredSessionIds()).toContain(sessionId);
  });

  test("create and load hydrate the backend-owned Main Agent identity into each session store", async () => {
    const createdStore = createChatHistoryStore();
    await createdStore.getState().ensureSession();
    expect(createdStore.getState().mainAgentOrdinal).toBeGreaterThan(900);
    expect(createdStore.getState().mainAgentDisplayName).toBe(
      `CAVEMAN ${createdStore.getState().mainAgentOrdinal}`,
    );

    const loadedStore = await openSessionStore("identity-load");
    expect(loadedStore.getState().mainAgentOrdinal).toBe(77);
    expect(loadedStore.getState().mainAgentDisplayName).toBe("CAVEMAN 77");
  });

  test("reopening one session awaits its model-binding restore before publishing the session to a context ring", async () => {
    const sessionId = "binding-gate-frontier-left";
    let release!: () => void;
    let started!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const entered = new Promise<void>((resolve) => { started = resolve; });
    bindingRestoreGates.set(sessionId, { promise: gate, started });
    const store = chatHistoryStoreForSessionId(sessionId);
    const opening = store.getState().loadSessionById(sessionId);
    await entered;
    // This is the previously untested race: the old fire-and-forget restore
    // let the session become visible while inference status still described
    // the stale default/local route, until the next foreground request.
    expect(store.getState().sessionId).toBeNull();
    release();
    await opening;
    expect(store.getState().sessionId).toBe(sessionId);
  });

  test("a newly created session also waits for the backend's model binding before its first context poll", async () => {
    const sessionId = `created-${created}`;
    let release!: () => void;
    let started!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const entered = new Promise<void>((resolve) => { started = resolve; });
    bindingRestoreGates.set(sessionId, { promise: gate, started });
    const store = createChatHistoryStore();
    const opening = store.getState().createNewSession();
    await entered;
    expect(store.getState().sessionId).toBeNull();
    release();
    await opening;
    expect(store.getState().sessionId).toBe(sessionId);
  });

  test("createNewSession on an owned store is refused", async () => {
    const storeA = await openSessionStore("new-owned");
    // `/new` used to call this on the surface's own store, turning session A's
    // store into a new session while A's registry entry survived.
    await expect(storeA.getState().createNewSession()).rejects.toThrow(
      /cannot become a new session/,
    );
    expect(storeA.getState().sessionId).toBe("new-owned");
  });

  test("a blank store reserved for a session cannot adopt a different one", async () => {
    const reserved = chatHistoryStoreForSessionId("reserved-a");
    expect(reserved.getState().sessionId).toBeNull();
    await expect(reserved.getState().loadSessionById("reserved-b")).rejects.toThrow(
      /cannot load session reserved-b/,
    );
  });

  test("detached caches are not ownership evidence", () => {
    const storeA = createChatHistoryStore();
    storeA.setState({ sessionId: "cache-a" });
    // A store that once displayed B keeps B's messages in a detached cache.
    // That is not ownership, and scanning it used to return A as B's owner.
    storeA.setState({ detachedMessages: { "cache-b": [] } as never });
    expect(findChatHistoryStore("cache-b")).toBeNull();
  });
});

describe("stopped sessions stay stopped", () => {
  beforeEach(() => {
    cancelSucceeds = true;
    unreadFetches = 0;
    stoppedSessions.clear();
    terminalProviderSessions.clear();
    freshUserSendPreflights.length = 0;
    resetChatHistoryRegistryForTests();
    useSessionRuntimeStore.setState({ bySession: {} });
  });

  test("a cancelled stream cannot redrive the inbox item it just released", () => {
    expect(canRedriveInboxAfterStream("cancelled", "abort")).toBe(false);
    expect(canRedriveInboxAfterStream("done", "abort")).toBe(false);
    expect(canRedriveInboxAfterStream("cancelled", null)).toBe(false);
    expect(canRedriveInboxAfterStream("error", null)).toBe(false);
    expect(canRedriveInboxAfterStream("streaming", null)).toBe(false);
    expect(canRedriveInboxAfterStream("done", "stop")).toBe(true);
  });

  test("Stop blocks automatic successor scheduling until the user continues", async () => {
    const store = createChatHistoryStore();
    store.setState({
      sessionId: "stopped-a",
      workspaceSelection: "just_chatting",
      activeRequestId: "req-stopped-a",
      activeAssistantMessageId: "assistant-stopped-a",
    });

    expect(await store.getState().stopActive()).toBe(true);
    expect(stoppedSessions.has("stopped-a")).toBe(true);
    expect(await store.getState().scheduleSuccessorTurnIfOwing("stopped-a")).toBe(false);
    expect(unreadFetches).toBe(0);

    store.setState({ activeRequestId: null, activeAssistantMessageId: null });
    await store.getState().sendMessage("continue", { persist: false }).catch(() => undefined);
    expect(stoppedSessions.has("stopped-a")).toBe(false);
    await store.getState().scheduleSuccessorTurnIfOwing("stopped-a");
    expect(unreadFetches).toBeGreaterThan(0);
  });

  test("a fresh Human message can reach inference after a terminal provider failure, but automated wakes cannot", async () => {
    const id = "quota-reset-now";
    terminalProviderSessions.add(id);
    const store = createChatHistoryStore();
    store.setState({ sessionId: id, workspaceSelection: "just_chatting" });
    await store.getState().sendMessage("continue", { persist: false }).catch(() => undefined);
    expect(freshUserSendPreflights).toEqual([id]);
    expect(terminalProviderSessions.has(id)).toBe(true);

    freshUserSendPreflights.length = 0;
    await store.getState().sendMessage("quota reset timer", { quotaResetRetry: true, persist: false }).catch(() => undefined);
    expect(freshUserSendPreflights).toEqual([]);
    await store.getState().sendMessage("workflow wake", {
      successorQueuedNonHuman: { kind: "workflow", content: "background completed", senderName: "Worker" } as never,
      persist: false,
    }).catch(() => undefined);
    expect(freshUserSendPreflights).toEqual([]);
  });

  test("a persisted Stop blocks successor turns after restart without retiring unread work", async () => {
    const sessionId = "stopped-on-restart";
    stoppedSessions.add(sessionId);
    const store = await openSessionStore(sessionId);
    const before = unreadFetches;
    expect(await store.getState().scheduleSuccessorTurnIfOwing(sessionId)).toBe(false);
    expect(unreadFetches).toBe(before);
    expect(stoppedSessions.has(sessionId)).toBe(true);
    await store.getState().sendMessage("Continue", { persist: false }).catch(() => undefined);
    expect(stoppedSessions.has(sessionId)).toBe(false);
  });

});

describe("deleting a session tears it down everywhere", () => {
  beforeEach(() => {
    deleted.length = 0;
    forgottenAccounting.length = 0;
    resetChatHistoryRegistryForTests();
    __resetIncognitoSessionsForTests();
    useSurfaceFocusStore.setState({ sessionBySurface: {}, focusedSurfaceId: null });
  });

  test("A deleting B clears B's own store and registration", async () => {
    const storeA = await openSessionStore("del-a");
    const storeB = await openSessionStore("del-b");
    useSurfaceFocusStore.getState().setSurfaceSession("surface-1", "del-a");

    await deleteSessionFromCatalog("del-b");

    expect(deleted).toEqual(["del-b"]);
    // B's store used to keep B's messages because only the executing store
    // reset itself, and B stayed registered.
    expect(findChatHistoryStore("del-b")).toBeNull();
    expect(storeB.getState().sessionId).toBeNull();
    expect(storeB.getState().messages).toEqual([]);
    // A is untouched.
    expect(storeA.getState().sessionId).toBe("del-a");
    expect(findChatHistoryStore("del-a")).toBe(storeA);
    expect(forgottenAccounting).toContain("del-b");
  });

  test("catalog deletion does not require any live ChatHistoryStore", async () => {
    expect(allChatHistoryStores()).toEqual([]);

    const result = await deleteSessionFromCatalog("disk-only");

    expect(result).not.toBeNull();
    expect(deleted).toEqual(["disk-only"]);
    expect(forgottenAccounting).toContain("disk-only");
  });

  test("re-opening a deleted session reads the backend, not a stale store", async () => {
    await openSessionStore("stale-a");
    await deleteSessionFromCatalog("stale-a");

    // It used to see `store.sessionId === "stale-a"`, skip the load and hand
    // back the deleted conversation from memory.
    const reopened = await openSessionStore("stale-a");
    expect(reopened.getState().messages[0]?.content).toBe("hello stale-a");
  });

  test("teardown clears a surface routed at the deleted session", async () => {
    await openSessionStore("routed-a");
    useSurfaceFocusStore.getState().setSurfaceSession("surface-1", "routed-a");

    forgetSessionEverywhere("routed-a");

    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-1"]).toBeNull();
  });

  test("teardown clears live generation metrics and the displayed runtime cursor", () => {
    useLiveGenerationMetricsStore.getState().start("metric-ghost", "message-1", 1);
    useSessionRuntimeStore.getState().applyEvent({
      sessionId: "metric-ghost",
      requestId: "request-1",
      status: "streaming",
    });
    useSessionRuntimeStore.getState().setDisplayedSessionId("metric-ghost");

    forgetSessionEverywhere("metric-ghost");

    expect(useLiveGenerationMetricsStore.getState().bySession["metric-ghost"]).toBeUndefined();
    expect(useSessionRuntimeStore.getState().bySession["metric-ghost"]).toBeUndefined();
    expect(useSessionRuntimeStore.getState().displayedSessionId).toBeNull();
  });

  test("delete-all clears keyed session state even when no chat store knows the session", async () => {
    useSessionAttentionStore.setState({ recordsBySession: { ghost: [] } });
    useLiveGenerationMetricsStore.getState().start("metric-ghost", "message-2", 2);
    expect(registeredSessionIds()).toEqual([]);

    const result = await deleteAllSessionsFromCatalog();

    expect(result).not.toBeNull();
    expect(Object.keys(useSessionAttentionStore.getState().recordsBySession)).toEqual([]);
    expect(Object.keys(useLiveGenerationMetricsStore.getState().bySession)).toEqual([]);
    expect(forgottenAccounting).toContain(null);
  });

  test("the reset leaves no gate or warning behind for a global scan to find", async () => {
    const store = await openSessionStore("reset-a");
    store.setState({
      pendingModelChange: { modelId: "m" } as never,
      visionWarning: { content: "x" } as never,
    });

    forgetSessionEverywhere("reset-a");

    expect(store.getState().pendingModelChange).toBeNull();
    expect(store.getState().visionWarning).toBeNull();
  });

  test("teardown restores the shared blank session state and releases incognito identity", async () => {
    const store = await openSessionStore("reset-owned-a");
    const keptGenerationParams = {
      ...store.getState().generationParams,
      temperature: 0.123,
    };
    store.setState({
      generationParams: keptGenerationParams,
      sessionListRefreshToken: 41,
      pendingAnchorUserMessageId: "anchor",
      smartPasteModal: { kind: "review" } as never,
      smartPasteAttachments: [{ id: "paste" }] as never,
      smartPasteError: "paste failed",
      smartPasteSinkHits: 3,
      lastCopiedMessageId: "copied-message",
      lastCopiedText: "copied text",
      titleInferenceCalls: 2,
      titleInferenceAttempts: 3,
      verificationSequence: 4,
      titleEventSequence: 5,
      statusCheckEventSequence: 6,
      generationEventSequence: 7,
      modeEventSequence: 8,
      lastCavemanPrompt: { prompt: "stale" } as never,
    });
    store.getState().setIncognito(true);
    const releasedIncognitoId = store.getState().incognitoSessionId;
    expect(releasedIncognitoId).not.toBeNull();

    forgetSessionEverywhere("reset-owned-a");

    const state = store.getState();
    const blank = blankChatSessionState();
    const resetOwnedState = Object.fromEntries(
      Object.keys(blank).map((key) => [key, state[key as keyof typeof blank]]),
    );
    expect(resetOwnedState).toEqual(blank);
    expect(state.generationParams).toEqual(keptGenerationParams);
    expect(state.sessionListRefreshToken).toBe(41);

    const nextIncognito = createChatHistoryStore();
    nextIncognito.getState().setIncognito(true);
    expect(nextIncognito.getState().incognitoSessionId).toBe(releasedIncognitoId);
    nextIncognito.getState().setIncognito(false);
  });
});

describe("routing outlives a mounted surface", () => {
  beforeEach(() => {
    resetChatHistoryRegistryForTests();
    useSurfaceFocusStore.setState({ sessionBySurface: {}, focusedSurfaceId: null });
  });

  test("opening a session works from a screen with no chat surface mounted", async () => {
    // The routing slot is seeded at app start, not by ChatSurface mounting.
    useSurfaceFocusStore.getState().setSurfaceSession("surface-1", null);

    const opened = await openSessionInFocusedSurface("from-dashboard");
    expect(opened).toBe(true);
    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-1"]).toBe("from-dashboard");
  });

  test("creating a session works from a screen with no chat surface mounted", async () => {
    useSurfaceFocusStore.getState().setSurfaceSession("surface-1", null);
    const madeOne = await createSessionInFocusedSurface();
    expect(madeOne).toBe(true);
    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-1"]).toMatch(/^created-/);
  });

  test("releasing one surface hands focus to a surviving one", () => {
    const routing = useSurfaceFocusStore.getState();
    routing.setSurfaceSession("surface-1", "keep-a");
    routing.setSurfaceSession("surface-2", "keep-b");
    routing.focusSurface("surface-2");

    routing.releaseSurface("surface-2");

    // Focus does not become null while another surface is still showing a
    // session, which is what made the model centre lose its owner.
    expect(useSurfaceFocusStore.getState().focusedSurfaceId).toBe("surface-1");
  });

  test("the second pane's session lives in the routing store", async () => {
    const routing = useSurfaceFocusStore.getState();
    routing.setSurfaceSession("surface-1", "pane-a");
    routing.setSurfaceSession("surface-2", "pane-b");
    routing.focusSurface("surface-2");

    await openSessionInFocusedSurface("pane-c");

    // Both the router and the renderer read the same value, so the right pane
    // cannot show B while routing says C.
    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-2"]).toBe("pane-c");
    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-1"]).toBe("pane-a");
    expect(useSurfaceFocusStore.getState().focusedSurfaceId).toBe("surface-2");
    expect(focusedSessionId()).toBe("pane-c");
  });

  test("clearing a focused extra surface cannot leave focus on its invisible slot", () => {
    const routing = useSurfaceFocusStore.getState();
    routing.setSurfaceSession("surface-1", "pane-a");
    routing.setSurfaceSession("surface-2", "pane-b");
    routing.focusSurface("surface-2");

    routing.setSurfaceSession("surface-2", null);
    routing.focusSurface("surface-2");

    expect(useSurfaceFocusStore.getState().focusedSurfaceId).toBe("surface-1");
    expect(focusedSessionId()).toBe("pane-a");
  });

  test("catalog open ignores stale worker focus and targets the ordinary chat surface", async () => {
    const routing = useSurfaceFocusStore.getState();
    routing.setSurfaceSession("surface-1", "parent-a");
    routing.setSurfaceSession("run:worker-b", "worker-b");
    routing.focusSurface("run:worker-b");

    const opened = await openSessionInFocusedSurface("ordinary-c");

    expect(opened).toBe(true);
    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-1"]).toBe("ordinary-c");
    expect(useSurfaceFocusStore.getState().sessionBySurface["run:worker-b"]).toBe("worker-b");
    expect(useSurfaceFocusStore.getState().focusedSurfaceId).toBe("surface-1");
    expect(focusedSessionId()).toBe("ordinary-c");
  });

  test("catalog create ignores stale worker focus and targets the ordinary chat surface", async () => {
    const routing = useSurfaceFocusStore.getState();
    routing.setSurfaceSession("surface-1", "parent-a");
    routing.setSurfaceSession("run:worker-b", "worker-b");
    routing.focusSurface("run:worker-b");

    const createdSession = await createSessionInFocusedSurface();

    expect(createdSession).toBe(true);
    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-1"]).toMatch(/^created-/);
    expect(useSurfaceFocusStore.getState().sessionBySurface["run:worker-b"]).toBe("worker-b");
    expect(useSurfaceFocusStore.getState().focusedSurfaceId).toBe("surface-1");
    expect(focusedSessionId()).toMatch(/^created-/);
  });

  test("forgetting the focused second-pane session retires that pane and focuses main chat", () => {
    const routing = useSurfaceFocusStore.getState();
    routing.setSurfaceSession("surface-1", "pane-a");
    routing.setSurfaceSession("surface-2", "pane-b");
    routing.focusSurface("surface-2");

    forgetSessionEverywhere("pane-b");

    const next = useSurfaceFocusStore.getState();
    expect("surface-2" in next.sessionBySurface).toBe(false);
    expect(next.focusedSurfaceId).toBe("surface-1");
    expect(focusedSessionId()).toBe("pane-a");
  });

  test("ordinary open after second-pane deletion cannot recreate the invisible slot", async () => {
    const routing = useSurfaceFocusStore.getState();
    routing.setSurfaceSession("surface-1", "pane-a");
    routing.setSurfaceSession("surface-2", "pane-b");
    routing.focusSurface("surface-2");
    forgetSessionEverywhere("pane-b");

    const opened = await openSessionInFocusedSurface("pane-c");

    expect(opened).toBe(true);
    const next = useSurfaceFocusStore.getState();
    expect(next.sessionBySurface["surface-1"]).toBe("pane-c");
    expect("surface-2" in next.sessionBySurface).toBe(false);
    expect(next.focusedSurfaceId).toBe("surface-1");
    expect(focusedSessionId()).toBe("pane-c");
  });

  test("closing a worker surface releases its route and hands focus to main chat", () => {
    const routing = useSurfaceFocusStore.getState();
    routing.setSurfaceSession("surface-1", "parent-a");
    routing.setSurfaceSession("run:worker-b", "worker-b");
    routing.focusSurface("run:worker-b");

    routing.releaseSurface("run:worker-b");

    const next = useSurfaceFocusStore.getState();
    expect("run:worker-b" in next.sessionBySurface).toBe(false);
    expect(next.focusedSurfaceId).toBe("surface-1");
    expect(focusedSessionId()).toBe("parent-a");
  });

  test("worker teardown removes its logical route and hands focus back to main chat", () => {
    const routing = useSurfaceFocusStore.getState();
    routing.setSurfaceSession("surface-1", "parent-a");
    routing.setSurfaceSession("run:worker-b", "worker-b");
    routing.focusSurface("run:worker-b");

    forgetSessionEverywhere("worker-b");

    expect("run:worker-b" in useSurfaceFocusStore.getState().sessionBySurface).toBe(false);
    expect(useSurfaceFocusStore.getState().focusedSurfaceId).toBe("surface-1");
    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-1"]).toBe("parent-a");
  });

  test("delegated-run surfaces cannot create an unreachable ordinary session through /new", () => {
    expect(() => assertCanCreateOrdinarySessionFromSurface("subagent")).toThrow(/not available inside a delegated-run surface/);
    expect(() => assertCanCreateOrdinarySessionFromSurface(null)).not.toThrow();
  });
});

describe("blank Code Mode state becomes owned by the session that blank chat creates", () => {
  beforeEach(() => {
    adoptedWorkspaceCalls.length = 0;
    adoptedPolicyCalls.length = 0;
    justChattingCalls.length = 0;
    resetChatHistoryRegistryForTests();
    forgetCodeModeSession("blank-adopt-a");
  });

  test("Just Chatting binds a blank workspace store when chat already has an identity", async () => {
    const chat = createChatHistoryStore();
    chat.setState({ sessionId: "workspace-lag-chat", workspaceSelection: "unselected", workspaceRoot: null });
    const blank = createCodeModeStore(null);
    // Reproduce the exact reported failure before React adopts the store.
    await expect(blank.getState().selectJustChatting()).rejects.toThrow(/requires a session identity/);
    const { store, sessionId } = await ensureWorkspaceSelectionOwner(chat, blank);
    await store.getState().selectJustChatting();
    expect(justChattingCalls).toEqual([sessionId]);
    expect(sessionId).toBe("workspace-lag-chat");
    expect(chat.getState().workspaceSelection).toBe("just_chatting");
    expect(blank.getState().sessionId).toBe(sessionId);
  });

  test("new and already-created sessions set project roots only on their durable owner", async () => {
    for (const existing of [false, true]) {
      const chat = createChatHistoryStore();
      if (existing) chat.setState({ sessionId: "workspace-lag-project" });
      chat.setState({ workspaceRoot: null, workspaceSelection: "unselected", saveCurrentSession: async () => undefined });
      const blank = createCodeModeStore(null);
      blank.setState({ refresh: async () => undefined });
      const { store, sessionId } = await ensureWorkspaceSelectionOwner(chat, blank);
      await store.getState().setWorkspaceRoot("E:/selected-project");
      expect(adoptedWorkspaceCalls.at(-1)).toEqual({ path: "E:/selected-project", sessionId });
      expect(chat.getState().workspaceSelection).toBe("project");
      expect(chat.getState().workspaceRoot).toBe("E:/selected-project");
    }
    expect(adoptedWorkspaceCalls).toHaveLength(2);
  });

  test("a registered owner is reused and a mismatched surface is refused", async () => {
    const chat = createChatHistoryStore();
    chat.setState({ sessionId: "workspace-registered", workspaceSelection: "unselected" });
    const registered = codeModeStoreForSessionId("workspace-registered");
    const blank = createCodeModeStore(null);
    expect((await ensureWorkspaceSelectionOwner(chat, blank)).store).toBe(registered);
    await expect(ensureWorkspaceSelectionOwner(chat, createCodeModeStore("another-session"))).rejects.toThrow(/active session changed/);
    expect(adoptedWorkspaceCalls).toEqual([]);
    expect(justChattingCalls).toEqual([]);
  });

  test("adopting a stale draft root cannot change an explicit Just Chatting selection", async () => {
    const owner = createChatHistoryStore();
    owner.setState({ sessionId: "chatting-draft-adoption", workspaceRoot: null, workspaceSelection: "just_chatting" });
    const blank = createCodeModeStore(null);
    blank.setState({ workspaceRoot: "E:/stale-root" });
    const count = adoptedWorkspaceCalls.length;
    await adoptBlankCodeModeStore(blank, "chatting-draft-adoption");
    expect(adoptedWorkspaceCalls).toHaveLength(count);
    expect(blank.getState().workspaceRoot).toBeNull();
    expect(owner.getState().workspaceSelection).toBe("just_chatting");
  });

  test("workspace root and edit policy survive blank surface to real session adoption", async () => {
    const owner = createChatHistoryStore();
    owner.setState({
      sessionId: "blank-adopt-a",
      workspaceRoot: null,
      editPolicy: "ledger",
      saveCurrentSession: async () => undefined,
    });
    const blank = createCodeModeStore(null);
    blank.setState({
      workspaceRoot: "E:/picked-before-first-send",
      editPolicy: "staging",
      refresh: async () => undefined,
    });

    await adoptBlankCodeModeStore(blank, "blank-adopt-a");

    expect(findCodeModeStore("blank-adopt-a")).toBe(blank);
    expect(blank.getState().sessionId).toBe("blank-adopt-a");
    expect(blank.getState().workspaceRoot).toBe("E:/picked-before-first-send");
    expect(blank.getState().editPolicy).toBe("staging");
    expect(owner.getState().workspaceRoot).toBe("E:/picked-before-first-send");
    expect(owner.getState().editPolicy).toBe("staging");
    expect(adoptedWorkspaceCalls).toEqual([
      { path: "E:/picked-before-first-send", sessionId: "blank-adopt-a" },
    ]);
    expect(adoptedPolicyCalls).toEqual([
      { policy: "staging", sessionId: "blank-adopt-a" },
    ]);
  });
});

describe("file citation selection survives same-root workspace rehydration", () => {
  test("durable workspace hydration reads selection instead of reissuing the project picker command", async () => {
    const code = createCodeModeStore("readonly-hydration");
    code.setState({ refresh: async () => undefined });
    const count = adoptedWorkspaceCalls.length;
    await code.getState().loadWorkspace("E:/stale-renderer-root");
    expect(code.getState().workspaceRoot).toBe("E:/persisted-project");
    expect(adoptedWorkspaceCalls).toHaveLength(count);
    await code.getState().loadWorkspace(null);
    expect(code.getState().lastError).toBeNull();
  });

  test("Just Chatting hydration does not turn a cave path into a project", async () => {
    const chat = createChatHistoryStore();
    chat.setState({ sessionId: "rootless-chat-hydration", workspaceRoot: null, workspaceSelection: "just_chatting" });
    const code = createCodeModeStore("rootless-chat-hydration");
    const count = adoptedWorkspaceCalls.length;
    await code.getState().loadWorkspace("E:/app/the_cave");
    expect(code.getState().workspaceRoot).toBeNull();
    expect(chat.getState().workspaceSelection).toBe("just_chatting");
    expect(adoptedWorkspaceCalls).toHaveLength(count);
  });

  test("reselecting the same Windows project root does not erase the file shown on first click", async () => {
    const code = createCodeModeStore("citation-same-root");
    code.setState({
      workspaceRoot: "E:/project",
      activeFilePath: "the_cave/2026-10-07-top-10-agent-harnesses-vs-code-dweller.md",
      activeFileContent: "# Agent Harnesses Compared with Code Dweller",
      refresh: async () => undefined,
    });
    // Same filesystem root in the spelling commonly returned by Windows Rust.
    await code.getState().setWorkspaceRoot("E:\\project", { persistSession: false });
    expect(code.getState().activeFilePath).toBe("the_cave/2026-10-07-top-10-agent-harnesses-vs-code-dweller.md");
    expect(code.getState().activeFileContent).toBe("# Agent Harnesses Compared with Code Dweller");
  });

  test("a genuinely different project still discards old selected-file content", async () => {
    const code = createCodeModeStore("citation-changed-root");
    code.setState({
      workspaceRoot: "E:/old-project",
      activeFilePath: "README.md",
      activeFileContent: "old workspace content",
      refresh: async () => undefined,
    });
    await code.getState().setWorkspaceRoot("E:/new-project", { persistSession: false });
    expect(code.getState().activeFilePath).toBeNull();
    expect(code.getState().activeFileContent).toBe("");
  });
});

describe("global observers see stores created after they mount", () => {
  beforeEach(() => {
    resetChatHistoryRegistryForTests();
  });

  test("the registry notifies when a session store appears", async () => {
    let notifications = 0;
    const unsubscribe = subscribeToChatHistoryRegistry(() => {
      notifications += 1;
    });

    await openSessionStore("observed-a");
    expect(notifications).toBeGreaterThan(0);
    unsubscribe();
  });

  test("a torn-down store leaves the collection", async () => {
    await openSessionStore("gone-a");
    expect(allChatHistoryStores()).toHaveLength(1);

    forgetSessionEverywhere("gone-a");

    // It used to accumulate forever and could win a first-match scan for a
    // pending gate belonging to a session that no longer exists.
    expect(allChatHistoryStores()).toHaveLength(0);
    expect(registeredSessionIds()).toEqual([]);
  });
});

describe("live runtimes are distinct from persistent session ownership", () => {
  test("a blank incognito runtime is discoverable while rendered and disappears with its surface", () => {
    resetChatHistoryRegistryForTests();
    __resetIncognitoSessionsForTests();
    releaseRenderedStore("incognito-live-surface");
    const store = createChatHistoryStore();
    store.getState().setIncognito(true);
    const runtimeId = store.getState().incognitoSessionId;
    expect(runtimeId).not.toBeNull();
    expect(allChatHistoryStores()).toEqual([]);

    let registryChanges = 0;
    const unsubscribe = subscribeToLiveChatHistoryStores(() => {
      registryChanges += 1;
    });
    trackRenderedStore("incognito-live-surface", store);

    expect(findLiveChatHistoryStore(runtimeId)).toBe(store);
    expect(chatStoreForEvent(runtimeId ?? undefined)).toBe(store);
    expect(allLiveChatHistoryStores()).toContain(store);
    expect(registryChanges).toBe(1);

    releaseRenderedStore("incognito-live-surface");
    expect(findLiveChatHistoryStore(runtimeId)).toBeNull();
    expect(registryChanges).toBe(2);
    unsubscribe();
    store.getState().setIncognito(false);
  });
});
