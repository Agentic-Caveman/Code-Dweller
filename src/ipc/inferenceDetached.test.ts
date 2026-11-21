import { expect, mock, test } from "bun:test";
import * as instrumentation from "../diagnostics/transitionInstrumentation";

type Invocation = { command: string; args: Record<string, unknown> };
const calls: Invocation[] = [];
let nextOutcome: "ok" | "error" | "unknown" = "ok";
let pendingPoll = true;
const completion = {
  requestId: "test-detached-request",
  finishReason: "stop",
  contentLength: 17,
  reasoningLength: 0,
  toolCallLength: 0,
  route: "frontier",
};

mock.module("../diagnostics/transitionInstrumentation", () => ({
  ...instrumentation,
  invoke: async (command: string, args: Record<string, unknown> = {}) => {
    calls.push({ command, args });
    if (command === "inference_generate_detached_start") return args.requestId;
    if (command === "inference_generate_detached_status") {
      if (pendingPoll) {
        pendingPoll = false;
        return { state: "running" };
      }
      if (nextOutcome === "error") {
        return { state: "failed", error: { code: "PROVIDER_UNAVAILABLE", message: "overloaded" } };
      }
      if (nextOutcome === "unknown") return { state: "unknown" };
      return { state: "completed", result: completion };
    }
    throw new Error("Unexpected inference invocation: " + command);
  },
}));

const {
  inferenceGenerate,
  pendingDetachedGenerationHandles,
  retireDetachedGenerationHandle,
} = await import("./inference");

test("starts once and short-polls completion instead of holding generate invoke", async () => {
  calls.length = 0;
  pendingPoll = true;
  nextOutcome = "ok";
  const result = await inferenceGenerate(
    [{ role: "user", content: "continue safely" }],
    { maxTokens: 500 },
    "test-detached-request", "host-a", "session-a",
  );
  expect(result).toEqual(completion);
  expect(calls.map((call) => call.command)).toEqual([
    "inference_generate_detached_start",
    "inference_generate_detached_status",
    "inference_generate_detached_status",
  ]);
  expect(calls.every((call) => call.command !== "inference_generate")).toBe(true);
  expect(calls[0]?.args.sessionId).toBe("session-a");
  expect(calls[1]?.args.sessionId).toBe("session-a");
});

test("typed terminal errors retain their code instead of becoming Object object", async () => {
  pendingPoll = false;
  nextOutcome = "error";
  try {
    await inferenceGenerate([], { background: true }, "utility-request");
    throw new Error("expected provider error");
  } catch (error) {
    expect(error).toEqual({ code: "PROVIDER_UNAVAILABLE", message: "overloaded" });
  }
});

test("lost backend registry never restarts the generation or replays tools", async () => {
  calls.length = 0;
  pendingPoll = false;
  nextOutcome = "unknown";
  await expect(inferenceGenerate([], {}, "missing-request", undefined, "session-a"))
    .rejects.toThrow("Completed tool effects were not replayed");
  expect(calls.filter((call) => call.command === "inference_generate_detached_start")).toHaveLength(1);
  expect(calls.filter((call) => call.command === "inference_generate")).toHaveLength(0);
});

test("Main-chat handle survives model completion until durable session save", async () => {
  const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  const storage = new Map<string, string>();
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: {
      sessionStorage: {
        getItem: (key: string) => storage.get(key) ?? null,
        setItem: (key: string, value: string) => { storage.set(key, value); },
      },
    },
  });
  try {
    nextOutcome = "ok";
    pendingPoll = false;
    await inferenceGenerate([], {}, "test-detached-request", "host-message", "session-saved");
    expect(pendingDetachedGenerationHandles()).toEqual([{
      requestId: "test-detached-request",
      sessionId: "session-saved",
      hostMessageId: "host-message",
      startedAt: expect.any(Number),
    }]);
    expect(JSON.stringify([...storage.values()])).not.toContain("messages");
    retireDetachedGenerationHandle("test-detached-request");
    expect(pendingDetachedGenerationHandles()).toEqual([]);
  } finally {
    if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
    else Reflect.deleteProperty(globalThis, "window");
  }
});
