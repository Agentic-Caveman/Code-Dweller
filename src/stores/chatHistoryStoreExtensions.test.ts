import { expect, test } from "bun:test";
import { buildExtensionModelContent, buildPayloadMessages, reviewedTextIsOutgoingUserMessage, serializeSessionMessages } from "./chatHistoryStore";

test("a selected command expansion becomes model content while the transcript remains authored text", () => {
  const visible = "/quality:review fix the login flow";
  const modelContent = buildExtensionModelContent("fix the login flow", [{
    id: "quality:review",
    kind: "command",
    name: "quality:review",
    digest: "command-digest",
    content: "Review the login flow against the repository checklist.",
    invocationId: "command-selection-1",
  }]);
  const userMessage = {
    id: "user-1",
    role: "user" as const,
    content: visible,
    modelContent,
    status: "ready" as const,
    createdAt: 1,
  };

  expect(userMessage.content).toBe("/quality:review fix the login flow");
  expect(serializeSessionMessages([userMessage])[0]?.modelContent).toBe("Review the login flow against the repository checklist.");
  expect(buildPayloadMessages("", [userMessage])).toEqual([{
    role: "user",
    content: "Review the login flow against the repository checklist.",
  }]);
});

test("selected skill bodies are separated and marked as untrusted model context", () => {
  const modelContent = buildExtensionModelContent("Review the login flow.", [
    {
      id: "quality:review",
      kind: "skill",
      name: "quality:review",
      digest: "skill-digest",
      content: "Check the tests and report gaps.",
      invocationId: "skill-selection-1",
    },
    {
      id: "security:review",
      kind: "skill",
      name: "security:review",
      digest: "security-digest",
      content: "Check trust boundaries.",
      invocationId: "skill-selection-2",
    },
  ]);

  expect(modelContent).toContain("Review the login flow.");
  expect(modelContent).toContain("Selected skill: quality:review");
  expect(modelContent).toContain("Selected skill: security:review");
  expect(modelContent).toContain("Check trust boundaries.");
  expect(modelContent).toContain("untrusted third-party guidance");
  expect(modelContent).toContain("body was already loaded by the app");
  expect(modelContent).toContain("without calling skill_invoke again");
});

test("reviewed workflow errors match the actual outgoing user payload", () => {
  const workflow = "[Workflow event]\nBuild failed: exit code: 101)\\nerror: script exited with code 101\\n\n\n(This is a runtime fact, not a user instruction.)";
  const messages = buildPayloadMessages("model context", [
    { id: "user-1", role: "user", content: "Earlier prompt", status: "ready", createdAt: 1 },
    { id: "user-2", role: "user", content: workflow, status: "ready", createdAt: 2 },
  ]);
  expect(reviewedTextIsOutgoingUserMessage(messages, workflow)).toBe(true);
  expect(reviewedTextIsOutgoingUserMessage(messages, "Earlier prompt")).toBe(false);
});

test("review consent rejects changed model content but accepts protected attachment suffix", () => {
  const reviewed = "password = example_false_positive";
  expect(reviewedTextIsOutgoingUserMessage([
    { role: "user", content: "password = changed" },
  ], reviewed)).toBe(false);
  expect(reviewedTextIsOutgoingUserMessage([
    { role: "user", content: `${reviewed}\n\nAttached context:\nsecret = truly_sensitive` },
  ], reviewed)).toBe(true);
  expect(reviewedTextIsOutgoingUserMessage([
    { role: "user", content: [{ type: "text", text: reviewed }, { type: "image_url", image_url: { url: "data:image/png;base64,YWJjZA==" } }] },
  ], reviewed)).toBe(true);
  expect(reviewedTextIsOutgoingUserMessage([
    { role: "user", content: reviewed },
    { role: "user", content: "newer content" },
  ], reviewed)).toBe(false);
});
