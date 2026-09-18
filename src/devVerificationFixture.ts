// Browser-only deterministic verification fixture. Installed exclusively in
// dev builds without the Tauri runtime so the Puppeteer lifecycle harness can
// inject chat and agent-run state. Never bundled behavior for production
// desktop runs, and never a source of model or runtime authority.
import { type ChatTimelineMessage } from "./stores/chatHistoryStore";
import { storeRenderedBySurface } from "./stores/surfaceFocusStore";
import { createChatHistoryStore } from "./stores/chatHistoryStore";
import { useComposerDraftStore, NEW_SESSION_DRAFT_KEY } from "./stores/composerDraftStore";
import { useFlintCapabilityStore } from "./stores/flintCapabilityStore";
import type { FlintCapabilityRequest } from "./ipc/flint";

export function installVerificationFixture() {
  // The harness drives the first surface, so the fixture writes to that
  // surface's store. It used to write to the module-scope instance, which was
  // the same object only because the first surface had not been given one.
  // The harness drives the first surface, so the fixture writes to whatever
  // store that surface is rendering — its session's store once it has one, and
  // its blank pre-session store before that.
  let detached: ReturnType<typeof createChatHistoryStore> | null = null;
  const surface = () => {
    const rendered = storeRenderedBySurface("surface-1");
    if (rendered) return rendered;
    detached ??= createChatHistoryStore();
    return detached;
  };
  (globalThis as Record<string, unknown>).__workflowVerification = {
    injectTimelineMessage(message: ChatTimelineMessage) {
      const state = surface().getState();
      surface().setState({ messages: [...state.messages, message] });
    },
    clearMessages() {
      surface().setState({ messages: [] });
    },
    clearComposer() {
      const draftKey =
        surface().getState().sessionId ??
        NEW_SESSION_DRAFT_KEY;
      useComposerDraftStore.getState().clearDraft(draftKey);
    },
    enqueueFlintCapabilityRequest(request: FlintCapabilityRequest) {
      // WS-D airlock grant card without a Tauri backend event.
      useFlintCapabilityStore.getState().enqueue(request);
    },
    assistantMessages(): string[] {
      return surface()
        .getState()
        .messages.filter((message) => message.role === "assistant" && message.status === "ready")
        .map((message) => message.content);
    },
  };
}
