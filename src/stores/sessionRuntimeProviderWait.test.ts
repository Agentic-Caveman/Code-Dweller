import { expect, test } from "bun:test";
import {
  applyProviderRecoveryEvent,
  applySessionRuntimeEvent,
  emptySessionRuntimeState,
} from "./sessionRuntimeStore";

test("provider wait preserves the original request and never changes another chat", () => {
  const sessionA = applySessionRuntimeEvent(emptySessionRuntimeState(), {
    sessionId: "chat-A",
    requestId: "request-A",
    status: "streaming",
    streamingMessageId: "assistant-A",
  });
  const both = applySessionRuntimeEvent(sessionA, {
    sessionId: "chat-B",
    requestId: "request-B",
    status: "streaming",
    streamingMessageId: "assistant-B",
  });
  const waiting = applyProviderRecoveryEvent(both, "request-A", true);
  expect(waiting.bySession["chat-A"].status).toBe("waiting_provider");
  expect(waiting.bySession["chat-A"].foregroundRequestId).toBe("request-A");
  expect(waiting.bySession["chat-A"].streamingMessageId).toBe("assistant-A");
  expect(waiting.bySession["chat-B"]).toBe(both.bySession["chat-B"]);
  expect(applyProviderRecoveryEvent(waiting, "request-A", true)).toBe(waiting);
  expect(applyProviderRecoveryEvent(waiting, "stale-request", false)).toBe(waiting);
  const resumed = applyProviderRecoveryEvent(waiting, "request-A", false);
  expect(resumed.bySession["chat-A"].status).toBe("streaming");
  expect(resumed.bySession["chat-A"].foregroundRequestId).toBe("request-A");
});

test("recovery progress survives completion but never leaks into the next request", () => {
  let state = applySessionRuntimeEvent(emptySessionRuntimeState(), { sessionId: "chat", requestId: "first", status: "streaming" });
  state = applyProviderRecoveryEvent(state, "first", true, { result: "retrying", attempt: 1, limit: 4 });
  state = applyProviderRecoveryEvent(state, "first", false, { result: "recovered", attempt: 1, limit: 4 });
  state = applySessionRuntimeEvent(state, { sessionId: "chat", requestId: "first", status: "idle" });
  expect(state.bySession.chat.providerRecovery?.result).toBe("recovered");
  state = applySessionRuntimeEvent(state, { sessionId: "chat", requestId: "next", status: "streaming" });
  expect(state.bySession.chat.providerRecovery).toBeUndefined();
  expect(applyProviderRecoveryEvent(state, "first", true, { result: "retrying", attempt: 2, limit: 4 })).toBe(state);
});
