import { describe, expect, it, beforeEach } from "vitest";
import { useComposerDraftStore, NEW_SESSION_DRAFT_KEY, newSessionDraftKeyForStore, registerComposerDraftSurface } from "./composerDraftStore";

function reset() {
  useComposerDraftStore.setState({ drafts: {}, order: [] });
}

describe("adoptNewSessionDraft", () => {
  it("keeps simultaneous blank chat surfaces isolated, including their paste text", () => {
    const firstSurface = {};
    const secondSurface = {};
    registerComposerDraftSurface(firstSurface, "main-1");
    registerComposerDraftSurface(secondSurface, "main-2");
    const firstKey = newSessionDraftKeyForStore(firstSurface);
    const secondKey = newSessionDraftKeyForStore(secondSurface);
    expect(firstKey).not.toBe(secondKey);
    useComposerDraftStore.getState().setDraftText(firstKey, "pasted only in first chat");
    expect(useComposerDraftStore.getState().draftFor(secondKey).text).toBe("");
    useComposerDraftStore.getState().setDraftText(secondKey, "second chat draft");
    useComposerDraftStore.getState().adoptNewSessionDraft("persisted-first", firstKey);
    expect(useComposerDraftStore.getState().draftFor("persisted-first").text).toBe("pasted only in first chat");
    expect(useComposerDraftStore.getState().draftFor(secondKey).text).toBe("second chat draft");
    expect(useComposerDraftStore.getState().draftFor(firstKey).text).toBe("");
    useComposerDraftStore.getState().clearDraft(secondKey);
    useComposerDraftStore.getState().clearDraft("persisted-first");
  });
  beforeEach(reset);

  it("carries pre-session typing onto the session that was just created", () => {
    const store = useComposerDraftStore.getState();
    store.setDraftText(NEW_SESSION_DRAFT_KEY, "half a thought");
    store.setStagedCommandNames(NEW_SESSION_DRAFT_KEY, ["telegram", "compact", "plan"]);

    useComposerDraftStore.getState().adoptNewSessionDraft("session-1");

    const state = useComposerDraftStore.getState();
    expect(state.draftFor("session-1")).toEqual({
      text: "half a thought",
      commandNames: ["telegram", "compact", "plan"],
    });
    expect(state.drafts[NEW_SESSION_DRAFT_KEY]).toBeUndefined();
  });

  it("does nothing when there is no pre-session draft", () => {
    useComposerDraftStore.getState().adoptNewSessionDraft("session-1");
    expect(useComposerDraftStore.getState().drafts).toEqual({});
  });

  it("never overwrites a draft the session already has", () => {
    const store = useComposerDraftStore.getState();
    store.setDraftText(NEW_SESSION_DRAFT_KEY, "stale");
    store.setDraftText("session-1", "the real one");

    useComposerDraftStore.getState().adoptNewSessionDraft("session-1");

    expect(useComposerDraftStore.getState().draftFor("session-1").text).toBe("the real one");
  });

  it("is a no-op for the pre-session key itself", () => {
    useComposerDraftStore.getState().setDraftText(NEW_SESSION_DRAFT_KEY, "typing");
    useComposerDraftStore.getState().adoptNewSessionDraft(NEW_SESSION_DRAFT_KEY);
    expect(useComposerDraftStore.getState().draftFor(NEW_SESSION_DRAFT_KEY).text).toBe("typing");
  });
});

describe("restoreQueuedText", () => {
  beforeEach(reset);

  it("restores the queued message without destroying the current draft or its staged command", () => {
    const drafts = useComposerDraftStore.getState();
    drafts.setDraftText("session-queued", "new thought");
    drafts.setStagedCommandNames("session-queued", ["telegram", "plan"]);
    drafts.restoreQueuedText("session-queued", "queued earlier");
    expect(useComposerDraftStore.getState().draftFor("session-queued")).toEqual({
      text: "queued earlier\n\nnew thought",
      commandNames: ["telegram", "plan"],
    });
  });

  it("restores an attachment-only queued message without overwriting other sessions", () => {
    const drafts = useComposerDraftStore.getState();
    drafts.setDraftText("other-session", "leave this alone");
    drafts.restoreQueuedText("session-queued", "");
    expect(useComposerDraftStore.getState().draftFor("session-queued").text).toBe("");
    expect(useComposerDraftStore.getState().draftFor("other-session").text).toBe("leave this alone");
  });
});
