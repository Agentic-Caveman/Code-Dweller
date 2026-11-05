import { afterEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import {
  acquireIncognitoSessionId,
  isIncognitoSessionId,
  releaseIncognitoSessionId,
  __resetIncognitoSessionsForTests,
} from "../src/lib/incognitoSession";

afterEach(() => {
  __resetIncognitoSessionsForTests();
});

/** Source with line endings normalized.
 *
 *  These assertions describe code, and a worktree checked out with CRLF holds
 *  the same code. Matching a bare "\n" made the result depend on the checkout
 *  rather than on what the test claims to verify — it passed here and failed
 *  in a sibling worktree for no reason anyone would call a defect. */
function sourceOf(relative: string): string {
  return readFileSync(new URL(relative, import.meta.url), "utf8").replace(/\r\n/g, "\n");
}

/**
 * A run with no owner is not a category — it is a caller that failed to name
 * one. Two produced them: the spoken-rewrite pass (the session's own model
 * rewriting the session's own answer) and every incognito turn. The backend
 * registered both with `session_id: None`, which made the active-runs list
 * disable their Stop button, which is why a kill-every-session control had to
 * exist to stop ordinary work.
 */

describe("ownerless runs", () => {
  test("the spoken rewrite takes an owner and forwards it to the request", () => {
    const source = sourceOf("../src/lib/speechRewrite.ts");
    expect(source).toContain("sessionId: string | null");
    // The owner reaches the backend, not just the function signature: sessionId
    // is the fifth argument of inferenceGenerate, so an omitted hostMessageId
    // still has to be passed through. Asserted as the adjacent pair, which says
    // what it means without depending on newline style.
    expect(source).toContain("        undefined,\n        // The owner is not optional.");
    expect(source).toContain("sessionId ?? undefined,");
    // Status is read for the owning session too, so a rewrite cannot be gated
    // on another session's loaded state.
    expect(source).toContain("inferenceGetStatus(sessionId ?? undefined)");
  });

  test("every spoken-rewrite caller names its session", () => {
    const app = sourceOf("../src/App.tsx");
    const store = sourceOf("../src/stores/chatHistoryStore.ts");
    const bridge = sourceOf("../src/lib/bridgeChatRouter.ts");

    expect(app).toContain("getSpokenText(message.content, runtimeSessionId)");
    expect(store).toContain("getSpokenText(spokenSource, runtimeSessionId)");
    expect(bridge).toContain("rewriteForSpeech(reply, routed.store.getState().sessionId)");
    // No caller may fall back to the one-argument form.
    expect(app).not.toContain("getSpokenText(message.content)");
    expect(store).not.toContain("getSpokenText(spokenSource)");
    expect(bridge).not.toContain("rewriteForSpeech(reply)");
  });
});

describe("incognito runtime identity", () => {
  test("ids are allocated lowest-free and reused once released", () => {
    expect(acquireIncognitoSessionId()).toBe("incognito-1");
    expect(acquireIncognitoSessionId()).toBe("incognito-2");
    expect(acquireIncognitoSessionId()).toBe("incognito-3");

    // A released id is the lowest free one again, so a long uptime does not
    // drift into incognito-47 with nothing else alive.
    releaseIncognitoSessionId("incognito-2");
    expect(acquireIncognitoSessionId()).toBe("incognito-2");
  });

  test("releasing an id nobody holds is harmless", () => {
    releaseIncognitoSessionId(null);
    releaseIncognitoSessionId(undefined);
    releaseIncognitoSessionId("incognito-9");
    expect(acquireIncognitoSessionId()).toBe("incognito-1");
  });

  test("incognito ids are recognizable so nothing tries to persist one", () => {
    expect(isIncognitoSessionId("incognito-1")).toBe(true);
    expect(isIncognitoSessionId("incognito-42")).toBe(true);
    expect(isIncognitoSessionId("sess-1786240458008440100")).toBe(false);
    expect(isIncognitoSessionId(null)).toBe(false);
    expect(isIncognitoSessionId("")).toBe(false);
  });

  test("the runtime owner is separate from the persistence owner", () => {
    const store = sourceOf("../src/stores/chatHistoryStore.ts");

    // Persistence owner stays null for incognito — nothing reaches disk.
    expect(store).toContain(
      "const runOwnerSessionId = get().incognito ? null : get().sessionId ?? reservationSessionId;",
    );
    // Runtime owner falls back to the live incognito id, so the request has an
    // owner the active-runs list and cancellation can address.
    expect(store).toContain(
      "const runtimeSessionId = runOwnerSessionId ?? get().incognitoSessionId;",
    );
  });

  test("leaving incognito returns the id rather than only nulling the field", () => {
    const store = sourceOf("../src/stores/chatHistoryStore.ts");
    const releases = store.match(/releaseIncognitoSessionId\(/g) ?? [];
    // setIncognito(false), createNewSession, loadSessionById, clearMessages.
    expect(releases.length).toBeGreaterThanOrEqual(4);
  });
});

describe("incognito keeps the picker root", () => {
  test("the backend treats an incognito id like the unscoped caller", () => {
    const source = sourceOf("../src-tauri/src/code_mode.rs");
    expect(source).toContain("if is_incognito_session_id(session_id) {");
    expect(source).toContain("pub(crate) fn is_incognito_session_id");
    // The fallback is scoped to incognito on purpose: a newly created session
    // starts rootless and must never inherit another session's picker.
    expect(source).toContain("starts rootless on purpose and must never inherit");
  });
});
