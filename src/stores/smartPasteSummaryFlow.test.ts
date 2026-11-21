import { afterEach, describe, expect, mock, test } from "bun:test";
import type { InferenceStreamRun } from "./inferenceStreamStore";
import { SMART_PASTE_SUMMARY_MAX_TOKENS } from "../lib/smartPasteSummary";

const realInference = await import("../ipc/inference");
mock.module("../ipc/inference", () => ({
  ...realInference,
  inferenceGetStatus: async () => ({ loaded: true }),
}));

const { createChatHistoryStore } = await import("./chatHistoryStore");
const { useInferenceStreamStore } = await import("./inferenceStreamStore");
const startStream = useInferenceStreamStore.getState().startStream;

afterEach(() => {
  useInferenceStreamStore.setState({ startStream });
});

function fakeResult(content: string, finishReason: string): InferenceStreamRun {
  return {
    status: "done",
    content,
    reasoningContent: "Internal reasoning that must not become the summary",
    errors: [],
    done: { finishReason },
  } as unknown as InferenceStreamRun;
}

function openPaste() {
  const store = createChatHistoryStore();
  const text = [
    "CUDA model launch logs:",
    ...Array.from({ length: 401 }, (_, index) => `[llama-server] timing row ${index + 1}: prompt and generation data`),
  ].join("\n");
  store.setState({
    smartPasteModal: {
      text,
      source: "native",
      sink: "composer",
      characterCount: text.length,
      openedAt: Date.now(),
    },
  });
  return store;
}

describe("Smart Paste generation and acceptance", () => {
  test("the 220-token output-limit failure retains the source and reports failure", async () => {
    const store = openPaste();
    const generation = mock(async () => fakeResult("**Preparing the_cave workspace**", "output_limit_reached"));
    useInferenceStreamStore.setState({ startStream: generation as unknown as typeof startStream });

    const attachment = await store.getState().summarizeSmartPaste();
    expect(attachment).toBeNull();
    expect(store.getState().smartPasteAttachments).toHaveLength(0);
    expect(store.getState().smartPasteModal?.text).toContain("CUDA model launch logs");
    expect(store.getState().smartPasteError).toContain("output limit");
    const [messages, params, , options] = generation.mock.calls[0] as unknown as [
      unknown[], { maxTokens: number; enableTools: boolean; background: boolean; smartPasteSummary: boolean; toolChoice?: unknown }, string, { sessionId?: string },
    ];
    expect(messages).toHaveLength(2);
    expect(params).toMatchObject({
      maxTokens: SMART_PASTE_SUMMARY_MAX_TOKENS,
      enableTools: false,
      background: true,
      smartPasteSummary: true,
    });
    expect(params.toolChoice).toBeUndefined();
    expect(JSON.stringify(messages)).toContain("only the text in the following user message");
    expect(JSON.stringify(messages)).not.toContain("Session working-root context:");
    expect(options).toBeDefined();
  });

  test("a complete summary becomes the attachment while retaining full source text", async () => {
    const store = openPaste();
    const summary = "The CUDA log initialized two GPUs, loaded the model, and recorded prompt and generation timings.";
    useInferenceStreamStore.setState({
      startStream: (async () => fakeResult(summary, "stop")) as typeof startStream,
    });

    const attachment = await store.getState().summarizeSmartPaste();
    expect(attachment?.summary).toBe(summary);
    expect(attachment?.text).toContain("CUDA model launch logs");
    expect(attachment?.mode).toBe("summary");
    expect(attachment?.sourceKind).toBe("paste");
    expect(store.getState().smartPasteModal).toBeNull();
    expect(store.getState().smartPasteAttachments).toHaveLength(1);
    expect(store.getState().smartPasteError).toBeNull();
  });
});
