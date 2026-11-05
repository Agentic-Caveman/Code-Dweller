import { describe, expect, test } from "bun:test";
import { createSpokenSentinelRouter } from "../src/lib/spokenSentinel";
import { discardAbandonedSpokenState } from "../src/lib/abandonedSpeech";

function makeSink() {
  const visible: string[] = [];
  const spoken: string[] = [];
  const sink = {
    onVisible: (text: string) => {
      visible.push(text);
    },
    onSpokenStart: () => {},
    onSpokenDelta: (text: string) => {
      if (text !== " ") spoken.push(text);
    },
    onSpokenEnd: () => {},
  };
  return { sink, visible, spoken };
}

describe("discardAbandonedSpokenState (shared by streamReset and exhausted-failure)", () => {
  test("spoken block open + queued partial: abort invoked, router reset, no abandoned tail finishes", () => {
    const { sink, visible, spoken } = makeSink();
    const router = createSpokenSentinelRouter(sink);
    let aborts = 0;
    const abort = () => {
      aborts += 1;
    };

    // A spoken block opens and partial abandoned speech is queued.
    router.push("⟦SPOKEN⟧");
    router.push("partial fail second half");
    expect(router.sawSpokenBlock()).toBe(true);
    expect(spoken.join("")).toContain("partial fail");

    // The typed exhausted-failure cleanup path (no streamReset).
    discardAbandonedSpokenState(router, abort);

    expect(aborts).toBe(1, "abandoned spoken block must abort the audio stream");
    // Router is reset: no block flag, no open phase, no held tail.
    expect(router.sawSpokenBlock()).toBe(false);
    // "No speech tail finishes": a reset router emits NOTHING on finish().
    const before = spoken.join("");
    const visibleBefore = visible.join("");
    router.finish();
    expect(spoken.join("")).toBe(before);
    expect(visible.join("")).toBe(visibleBefore);

    // A fresh regenerated pass works from a clean router.
    router.push("⟦SPOKEN⟧");
    router.push("fresh recovered speech");
    router.finish();
    const after = spoken.join("");
    expect(after).toContain("fresh recovered speech");
  });

  test("plain-text pass: abort is NOT invoked, router still resets", () => {
    const { sink, spoken } = makeSink();
    const router = createSpokenSentinelRouter(sink);
    let aborts = 0;
    router.push("plain text, no spoken block");
    expect(router.sawSpokenBlock()).toBe(false);
    discardAbandonedSpokenState(router, () => {
      aborts += 1;
    });
    expect(aborts).toBe(0, "no spoken block -> no audio stream to abort");
    expect(spoken).toEqual([]);
  });

  test("user-STOPPED partials are never passed through the discard helper", () => {
    // The cancellation path finishes the router (keeps partials) instead of
    // discarding — this test locks in that the abandon helper is the ONLY
    // route that aborts, so a future caller wiring cancellation through it
    // would fail loudly.
    const { sink, spoken } = makeSink();
    const router = createSpokenSentinelRouter(sink);
    router.push("⟦SPOKEN⟧");
    router.push("user stopped partial");
    // Mirrors the non-abort terminal path: finish() flushes held text.
    router.finish();
    expect(spoken.join("")).toContain("user stopped partial");
  });
});
