// Image generation (docs/specs/image-generation.md) — the display and
// persistence half. The transport half is covered by Rust unit tests in
// `image_generation.rs`.

import { describe, expect, mock, test } from "bun:test";
import {
  applyImageCardEvent,
  normalizeImageCardEvent,
  normalizeToolTimeline,
  stripTimelineImageFrames,
  type ImageCardItem,
  type ToolTimeline,
} from "../src/lib/toolTimeline";
import type { ExecutionEvent } from "../src/ipc/executionStream";

const HOST = { messageId: "assistant-1", source: "chat" as const, requestId: "req-1" };

function timeline(): ToolTimeline {
  return { schemaVersion: 1, host: HOST, items: [] };
}

function event(type: string, extra: Record<string, unknown> = {}): ExecutionEvent {
  return {
    type,
    imageId: "image-1",
    providerId: "chatgpt",
    hostMessageId: "assistant-1",
    ...extra,
  };
}

function card(result: ToolTimeline): ImageCardItem {
  const item = result.items.find((entry) => entry.kind === "imageCard");
  if (!item || item.kind !== "imageCard") throw new Error("no image card");
  return item;
}

describe("generated-image cards", () => {
  test("the four lifecycle events decode; unrelated events do not", () => {
    expect(normalizeImageCardEvent(event("imageGenerationStarted"))?.status).toBe("generating");
    expect(normalizeImageCardEvent(event("imageGenerationProgressed"))?.status).toBe("generating");
    expect(normalizeImageCardEvent(event("imageGenerationCompleted"))?.status).toBe("ready");
    expect(normalizeImageCardEvent(event("imageGenerationFailed"))?.status).toBe("failed");
    expect(normalizeImageCardEvent(event("toolExecuted"))).toBeNull();
    // Without an imageId there is nothing to key the card on.
    expect(normalizeImageCardEvent({ type: "imageGenerationStarted" })).toBeNull();
  });

  test("one image is one card from placeholder to result", () => {
    let state = timeline();
    for (const raw of [
      event("imageGenerationStarted", { prompt: "a lighthouse" }),
      event("imageGenerationProgressed", { imageBase64: "cA==" }),
      event("imageGenerationCompleted", {
        imageBase64: "Zg==",
        path: "C:/sessions/images/s1/image-1.png",
        mimeType: "image/png",
        width: 1254,
        height: 1254,
        byteLength: 545059,
        modelId: "gpt-5.6-sol",
      }),
    ]) {
      state = applyImageCardEvent(state, normalizeImageCardEvent(raw)!);
    }
    expect(state.items).toHaveLength(1);
    const item = card(state);
    expect(item.status).toBe("ready");
    expect(item.imageBase64).toBe("Zg==");
    expect(item.partial).toBe(false);
    // §6.3: the placeholder reserves the result's footprint, so the dimensions
    // and the prompt set by earlier events must survive later ones.
    expect(item.prompt).toBe("a lighthouse");
    expect(item.width).toBe(1254);
    expect(item.modelId).toBe("gpt-5.6-sol");
  });

  // §6.4 — the backend stream enforces final-over-partial precedence, and so
  // must the reducer: the two are ordered by different clocks, so a partial
  // that lands after the result must not repaint a finished image.
  test("a late partial frame cannot overwrite a completed image", () => {
    let state = applyImageCardEvent(
      timeline(),
      normalizeImageCardEvent(event("imageGenerationCompleted", { imageBase64: "Zg==", path: "p.png" }))!,
    );
    state = applyImageCardEvent(
      state,
      normalizeImageCardEvent(event("imageGenerationProgressed", { imageBase64: "cA==" }))!,
    );
    expect(card(state).imageBase64).toBe("Zg==");
    expect(card(state).status).toBe("ready");
  });

  test("a failure keeps the provider's own message", () => {
    const state = applyImageCardEvent(
      timeline(),
      normalizeImageCardEvent(
        event("imageGenerationFailed", {
          classification: "rate_limited",
          providerMessage: "Too many requests",
        }),
      )!,
    );
    expect(card(state).status).toBe("failed");
    expect(card(state).error).toBe("Too many requests");
    expect(card(state).classification).toBe("rate_limited");
  });

  // §7 — the durable record is the file on disk plus the path on the card. A
  // session file that carried the base64 would grow by the size of every image
  // ever generated in it.
  test("frames are stripped before persistence and the path survives", () => {
    const state = applyImageCardEvent(
      timeline(),
      normalizeImageCardEvent(
        event("imageGenerationCompleted", { imageBase64: "Zg==", path: "p.png", width: 1254, height: 1254 }),
      )!,
    );
    const persisted = stripTimelineImageFrames(state)!;
    expect(card(persisted).imageBase64).toBeUndefined();
    expect(card(persisted).path).toBe("p.png");
    expect(card(persisted).width).toBe(1254);
    // Timelines with nothing to strip are returned as-is, not rebuilt.
    expect(stripTimelineImageFrames(persisted)).toBe(persisted);
  });

  test("a restored card drops any frame it was persisted with", () => {
    const restored = normalizeToolTimeline({
      schemaVersion: 1,
      host: HOST,
      items: [
        {
          kind: "imageCard",
          id: "image-1",
          status: "ready",
          providerId: "chatgpt",
          path: "p.png",
          imageBase64: "Zg==",
        },
        // A card with no recognizable status is not trusted to drive a render.
        { kind: "imageCard", id: "image-2", status: "who-knows", providerId: "chatgpt" },
      ],
    })!;
    expect(restored.items).toHaveLength(1);
    expect(card(restored).imageBase64).toBeUndefined();
    expect(card(restored).path).toBe("p.png");
  });
});

// §5 — with no ChatGPT subscription connected the command must be unavailable
// with the reason given: not silently absent, and not a runtime failure after
// the user has already committed to the request.
describe("/image availability", () => {
  async function dispatchImage(
    availability: { available: boolean; reason: string | null },
    sendSkill = mock(async () => {}),
  ) {
    mock.module("../src/ipc/imageGeneration", () => ({
      imageGenerationAvailability: async () => ({
        providerId: "chatgpt",
        disclosure: "Sends the prompt to ChatGPT.",
        ...availability,
      }),
      generatedImageData: async () => null,
    }));
    const { dispatchSlashCommand } = await import("../src/lib/slashCommands");
    const replies: string[] = [];
    const result = await dispatchSlashCommand("/image a lighthouse in fog", {
      startNewSession: async () => {},
      openModelCenter: () => {},
      interrupt: async () => false,
      steer: async () => false,
      insertAssistantMessage: (content: string) => {
        replies.push(content);
        return "message-1";
      },
      runCompact: async () => ({ ok: true } as never),
      getSessionGoal: () => null,
      setSessionGoal: async () => {},
      listSkills: async () => [],
      readSkill: async () => ({ id: "x", name: "x", content: "" }),
      sendSkill,
      createLoop: async () => ({ ok: false } as never),
      listLoops: async () => [],
      stopLoop: async () => ({ ok: false } as never),
      armPlanFirst: () => {},
    });
    return { result, replies, sendSkill };
  }

  test("an unavailable provider refuses up front and keeps the prompt", async () => {
    const { result, replies, sendSkill } = await dispatchImage({
      available: false,
      reason: "No ChatGPT subscription is connected.",
    });
    expect(result.handled).toBe(true);
    // The user's text is not thrown away by a refusal they could not predict.
    expect(result.keepInput).toBe(true);
    expect(sendSkill).not.toHaveBeenCalled();
    expect(replies.join(" ")).toContain("No ChatGPT subscription is connected.");
  });

  test("an available provider routes through the same tool the model calls", async () => {
    const sendSkill = mock(async () => {});
    const { result } = await dispatchImage({ available: true, reason: null }, sendSkill);
    expect(result.handled).toBe(true);
    expect(result.keepInput).toBe(false);
    expect(sendSkill).toHaveBeenCalledTimes(1);
    const [skill, args] = sendSkill.mock.calls[0] as unknown as [
      { content: string },
      string,
    ];
    expect(args).toBe("a lighthouse in fog");
    expect(skill.content).toContain("create_image");
    // The disclosure travels with the invocation, not just the help text.
    expect(skill.content).toContain("Sends the prompt to ChatGPT.");
  });
});
