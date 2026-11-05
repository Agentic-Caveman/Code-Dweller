import { describe, expect, it, beforeEach } from "vitest";
import { useComposerDraftStore, NEW_SESSION_DRAFT_KEY } from "./composerDraftStore";

function reset() {
  useComposerDraftStore.setState({ drafts: {}, order: [] });
}

describe("adoptNewSessionDraft", () => {
  beforeEach(reset);

  it("carries pre-session typing onto the session that was just created", () => {
    const store = useComposerDraftStore.getState();
    store.setDraftText(NEW_SESSION_DRAFT_KEY, "half a thought");
    store.setStagedCommandName(NEW_SESSION_DRAFT_KEY, "plan");

    useComposerDraftStore.getState().adoptNewSessionDraft("session-1");

    const state = useComposerDraftStore.getState();
    expect(state.draftFor("session-1")).toEqual({
      text: "half a thought",
      commandName: "plan",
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
