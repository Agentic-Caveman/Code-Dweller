import { expect, test } from "bun:test";

import { apiModelSupportsFast } from "./fastMode";

test("OpenAI rows match exact ids and dated snapshots, not shared prefixes", () => {
  expect(apiModelSupportsFast("openai", "gpt-5.5")).toBe(true);
  expect(apiModelSupportsFast("openai", "GPT-6-Sol")).toBe(true);
  expect(apiModelSupportsFast("openai", "gpt-4.1-2025-04-14")).toBe(true);
  expect(apiModelSupportsFast("openai", "gpt-5.3-chat-latest")).toBe(false);
  expect(apiModelSupportsFast("openai", "gpt-5-nano")).toBe(false);
  expect(apiModelSupportsFast("openai", "gpt-4.1-preview")).toBe(false);
});

test("Anthropic fast mode covers Opus 5, 5.5 and 4.8 on the API and the subscription", () => {
  expect(apiModelSupportsFast("anthropic", "claude-opus-5")).toBe(true);
  expect(apiModelSupportsFast("anthropic", "claude-opus-5-5")).toBe(true);
  expect(apiModelSupportsFast("claude-subscription", "claude-opus-4-8")).toBe(true);
  // Opus 4.7's fast mode was withdrawn and now errors.
  expect(apiModelSupportsFast("anthropic", "claude-opus-4-7")).toBe(false);
  expect(apiModelSupportsFast("anthropic", "claude-sonnet-5")).toBe(false);
});

test("providers without a documented tier never offer it", () => {
  for (const provider of ["google", "openrouter", "xai", "chatgpt"]) {
    expect(apiModelSupportsFast(provider, "gpt-5.5")).toBe(false);
  }
});
