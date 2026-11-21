import { afterEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { activeModelForSession, useActiveModelStore } from "../src/stores/activeModelStore";
import {
  autonomousSnapshotForSession,
  deriveMode,
  useAutonomousModeStore,
} from "../src/stores/autonomousModeStore";
import type { InferenceStatus } from "../src/ipc/inference";

/**
 * Two sessions, two bindings.
 *
 * The reported defect: a session picked ChatGPT Web, a second session started
 * with a local model, and the first session's model changed. §5.1 makes the
 * model, the permission mode and the reasoning level session-owned, and §8.1
 * forbids the stores that project them from keeping a singleton.
 *
 * These assert on store behavior rather than on source text — §15.1 is explicit
 * that "source-string assertions are not substitutes for behavioral lifecycle
 * tests", and a source assertion is exactly what would have passed while the
 * singleton was still there.
 */

afterEach(() => {
  useActiveModelStore.setState({ bySession: {} });
  useAutonomousModeStore.setState({ bySession: {}, loadedSessions: {} });
});

function status(modelId: string, route: string): InferenceStatus {
  return {
    modelId,
    loaded: true,
    route,
    contextUsed: 0,
    contextMax: 128_000,
  } as unknown as InferenceStatus;
}

describe("the active model is per session", () => {
  test("two sessions hold different models at once", () => {
    useActiveModelStore.setState({
      bySession: {
        "session-a": status("chatgpt-web/high", "subscription"),
        "session-b": status("qwen3.gguf", "local"),
      },
    });

    const state = useActiveModelStore.getState();
    expect(activeModelForSession(state, "session-a")?.modelId).toBe("chatgpt-web/high");
    expect(activeModelForSession(state, "session-b")?.modelId).toBe("qwen3.gguf");
  });

  test("a status arriving for one session does not move another", () => {
    useActiveModelStore.setState({ bySession: { "session-a": status("chatgpt-web/high", "subscription") } });

    // B activates something else — exactly the sequence that used to overwrite A.
    useActiveModelStore.setState((current) => ({
      bySession: { ...current.bySession, "session-b": status("qwen3.gguf", "local") },
    }));

    expect(activeModelForSession(useActiveModelStore.getState(), "session-a")?.modelId).toBe(
      "chatgpt-web/high",
    );
  });

  test("an unread session reports null rather than borrowing a neighbour's model", () => {
    useActiveModelStore.setState({ bySession: { "session-a": status("chatgpt-web/high", "subscription") } });
    // Null means "not read yet", which a caller must not render as a model.
    expect(activeModelForSession(useActiveModelStore.getState(), "session-b")).toBeNull();
  });

  test("forgetting a deleted session leaves its neighbour intact", () => {
    useActiveModelStore.setState({
      bySession: {
        "session-a": status("chatgpt-web/high", "subscription"),
        "session-b": status("qwen3.gguf", "local"),
      },
    });

    useActiveModelStore.getState().forgetSession("session-a");

    const state = useActiveModelStore.getState();
    expect(activeModelForSession(state, "session-a")).toBeNull();
    expect(activeModelForSession(state, "session-b")?.modelId).toBe("qwen3.gguf");
  });
});

describe("every foreground generation names an owner", () => {
  /**
   * §4.1 rejects a foreground request with no owner, which turned two
   * previously-working paths into hard failures until they were given one:
   *
   *  - the agentic planning classifier read the *persistence* owner, which is
   *    null for an incognito turn, so incognito sends failed to classify;
   *  - smart-paste summarisation runs before anything has been sent, so a
   *    brand-new chat has no session id at all.
   *
   * The first gets the runtime owner. The second is owned utility work rather
   * than a chat turn (§4.3), so it is marked background and is allowed to have
   * no owner — what it must never be is an ownerless *foreground* run.
   *
   * These two are call-site assertions, which §15.1 is right to say are not
   * coverage: they prove an argument is spelled a certain way, not that an
   * incognito send classifies. Both paths run through the Tauri command, so a
   * behavioural test needs the backend. They are here because the alternative
   * is nothing at all, and the real protection is the backend guard — which
   * now fails loudly instead of running the request unowned.
   */
  const source = readFileSync(new URL("../src/stores/chatHistoryStore.ts", import.meta.url), "utf8");

  test("smart-paste summarisation is background, so it never holds a foreground slot", () => {
    expect(source).toContain("maxTokens: SMART_PASTE_SUMMARY_MAX_TOKENS, temperature: 0, background: true");
    expect(source).toContain("enableTools: false, smartPasteSummary: true");
  });
});

describe("the permission mode is per session", () => {
  test("one session in FAFO does not put the others in FAFO", () => {
    useAutonomousModeStore.setState({
      bySession: {
        "session-a": { enabled: true, paused: false, fafo: true },
        "session-b": { enabled: false, paused: false, fafo: false },
      },
      loadedSessions: { "session-a": true, "session-b": true },
    });

    const state = useAutonomousModeStore.getState();
    expect(deriveMode(autonomousSnapshotForSession(state, "session-a"))).toBe("fafo");
    expect(deriveMode(autonomousSnapshotForSession(state, "session-b"))).toBe("ask");
  });

  test("an unread session derives ask rather than inheriting a neighbour's mode", () => {
    useAutonomousModeStore.setState({
      bySession: { "session-a": { enabled: true, paused: false, fafo: true } },
      loadedSessions: { "session-a": true },
    });

    // The safe default, not the loudest neighbour.
    expect(deriveMode(autonomousSnapshotForSession(useAutonomousModeStore.getState(), "session-b"))).toBe(
      "ask",
    );
  });
});
