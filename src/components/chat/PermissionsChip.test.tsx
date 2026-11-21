import { describe, expect, test, beforeEach } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { PermissionsChip, inheritedPermissionPresentation, presentedSessionPermissionMode } from "./PermissionsChip";
import { WorkerAuthorityProvider } from "../../stores/workerAuthorityContext";
import { useAutonomousModeStore } from "../../stores/autonomousModeStore";
import { ChatHistoryStoreProvider } from "../../stores/chatHistoryContext";
import { createChatHistoryStore } from "../../stores/chatHistoryStore";

// Snapshot of the store shape the chip reads; reset per test so one case's
// session never leaks into the next.
function resetStore(
  bySession: Record<string, { enabled: boolean; paused: boolean; fafo: boolean } | null> = {},
) {
  useAutonomousModeStore.setState({
    bySession,
    loadedSessions: Object.fromEntries(Object.keys(bySession).map((key) => [key, true])),
  });
}

let chipSurfaceCounter = 0;

function renderChip(
  props: { compact?: boolean },
  worker?: { parentSessionId: string; runLabel: string },
): string {
  // The chip reads its surface's session, so the harness supplies one the way
  // the app does. It used to render with no provider and silently fall through
  // to the module-scope store — the very substitution this suite exists to rule
  // out for the sessions it does assert on.
  // A fresh session per render: two stores claiming one session id is exactly
  // what the registry now refuses, and the harness must not ask for it.
  const store = createChatHistoryStore();
  store.setState({ sessionId: `chip-surface-${chipSurfaceCounter++}` });
  const chip = createElement(ChatHistoryStoreProvider, {
    store,
    children: createElement(PermissionsChip, props),
  });
  return renderToStaticMarkup(
    worker ? createElement(WorkerAuthorityProvider, { value: worker }, chip) : chip,
  );
}

describe("worker permission chip authority", () => {
  beforeEach(() => resetStore());

  test("before session creation, the selector displays the global default, not unscoped Ask", () => {
    const unscopedAsk = { enabled: false, paused: false, fafo: false };
    expect(presentedSessionPermissionMode(null, unscopedAsk, "fafo")).toBe("fafo");
    expect(presentedSessionPermissionMode(null, null, "autonomous")).toBe("autonomous");
    expect(presentedSessionPermissionMode(null, null, "ask")).toBe("ask");
  });

  test("a real session's Ask posture wins over a global FAFO default", () => {
    expect(presentedSessionPermissionMode(
      "session-with-ask",
      { enabled: false, paused: false, fafo: false },
      "fafo",
    )).toBe("ask");
    expect(presentedSessionPermissionMode(
      "session-with-fafo",
      { enabled: true, paused: false, fafo: true },
      "ask",
    )).toBe("fafo");
  });

  test("an ordinary chat surface renders the editable chip (no inherited marker)", () => {
    const markup = renderChip({ compact: false });
    expect(markup).toContain('data-permissions-chip="true"');
    expect(markup).not.toContain("data-permissions-inherited");
  });

  test("a delegated-run surface marks the chip as inherited", () => {
    const markup = renderChip(
      { compact: false },
      { parentSessionId: "sess-parent-chat", runLabel: "CODING 2" },
    );
    expect(markup).toContain('data-permissions-chip="true"');
    expect(markup).toContain('data-permissions-inherited="true"');
    // Read-only: the trigger names the inheritance in its accessible title.
    expect(markup).toContain("inherited");
  });

  test("the inherited chip's display derives from the PARENT session's snapshot, not the run's", () => {
    // The parent is Autonomous — the posture run_turn derives per turn. The
    // run session itself has no state at all; reading THAT is the old lie.
    resetStore({ "sess-parent-chat": { enabled: true, paused: false, fafo: false } });
    const state = useAutonomousModeStore.getState();

    const presentation = inheritedPermissionPresentation(
      // The exact lookup the chip performs: keyed by the parent session.
      (state.bySession["sess-parent-chat"] ?? null) as Parameters<
        typeof inheritedPermissionPresentation
      >[0],
    );
    expect(presentation.mode).toBe("autonomous");
    expect(presentation.label).toBe("Autonomous");

    // The run session's own bucket is empty — the old chip read this and
    // displayed "ask" over an Autonomous-executing worker.
    const runBucket = state.bySession["sess-run-1"] ?? null;
    expect(runBucket).toBeNull();
  });

  test("a paused Autonomous parent displays as ask, matching the backend's effective posture", () => {
    // enabled && paused derives Manual (§5.1) — the chip must agree.
    const presentation = inheritedPermissionPresentation({
      enabled: true,
      paused: true,
      fafo: false,
    });
    expect(presentation.mode).toBe("ask");
    expect(presentation.tone).toBe("green");
  });

  test("a FAFO parent displays as FAFO on the worker surface", () => {
    const presentation = inheritedPermissionPresentation({
      enabled: true,
      paused: false,
      fafo: true,
    });
    expect(presentation.mode).toBe("fafo");
    expect(presentation.tone).toBe("red");
  });

  test("a missing parent snapshot falls back to ask, never to a guessed mode", () => {
    const presentation = inheritedPermissionPresentation(null);
    expect(presentation.mode).toBe("ask");
  });
});
