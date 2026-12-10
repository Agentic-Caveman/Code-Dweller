import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
const chatHistoryStoreSource = readFileSync(new URL("../src/stores/chatHistoryStore.ts", import.meta.url), "utf8");
const permissionPromptSource = readFileSync(new URL("../src/components/PermissionPrompt.tsx", import.meta.url), "utf8");

describe("reasoning display and generation", () => {

  test("no-think never reaches generation; only the reasoning selector suppresses thinking", () => {
    const inferenceTsSource = readFileSync(new URL("../src/ipc/inference.ts", import.meta.url), "utf8");
    const inferenceRsSource = readFileSync(new URL("../src-tauri/src/inference.rs", import.meta.url), "utf8");

    // The composer toggle hides reasoning in the chat and is not read by the
    // send path. The per-role reasoning selector (Off on a local
    // boolean-thinking model) is the one thing that suppresses thinking.
    expect(chatHistoryStoreSource).not.toContain("noThinkSupported");
    expect(chatHistoryStoreSource).toContain("let suppressThinking = false;");
    expect(chatHistoryStoreSource).toContain("localReasoning?.thinkingToggle");
    expect(chatHistoryStoreSource).toContain("suppressThinking,");
    expect(inferenceTsSource).toContain("suppressThinking?: boolean");
    expect(inferenceTsSource).toContain("NoThinkMechanism");
    expect(inferenceRsSource).toContain("pub suppress_thinking: bool");
    expect(inferenceRsSource).toContain("fn no_think_mechanism_for_template");
    expect(inferenceRsSource).toContain('"chat_template_kwargs"');
  });

});

describe("permission prompt ownership", () => {

  test("permission prompt is scoped to its own re-entrant chat surface", () => {
    // The prompt now reads its owner from the re-entrant ChatSurface store
    // provider rather than crawling the DOM for the closest surface.
    expect(permissionPromptSource).toContain("useChatHistoryStoreForSurface");
    expect(permissionPromptSource).toContain("data-permission-session-id={activeRequest.sessionId}");
  });
});
