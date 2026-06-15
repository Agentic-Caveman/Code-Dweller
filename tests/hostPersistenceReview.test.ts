import { beforeEach, describe, expect, mock, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

// SEC-PERSIST-001 (Phase 4): prove the user-visible review path for typed host
// persistence — the broker's `persistenceRequested` event becomes a review card
// that shows the persistence kind/details, and approve/deny routes to the broker
// command `host_persistence_resolve`. The broker IPC is mocked so no Tauri
// runtime is needed; the store is imported dynamically so the mock is in place
// before the module graph loads.

const resolveCalls: Array<{ requestId: string; approved: boolean }> = [];
mock.module("../src/ipc/hostPersistence", () => ({
  hostPersistenceResolve: async (requestId: string, approved: boolean) => {
    resolveCalls.push({ requestId, approved });
    return { requestId, approved, executed: approved, ok: approved, detail: "" };
  },
  hostPersistenceListPending: async () => [],
}));

const { usePermissionStore, isPersistencePendingReviewEvent, toPersistenceReviewRequest } =
  await import("../src/stores/permissionStore");
const { PermissionPromptCard } = await import("../src/components/PermissionPrompt");

const brokerEvent = {
  type: "persistenceRequested",
  requestId: "persist-1",
  persistenceType: "scheduled-task",
  kind: "scheduled-task",
  kindLabel: "Scheduled task",
  origin: "agent-subprocess",
  decision: "escalated",
  disposition: "pending_user_review",
  name: "cd-autostart",
  target: "C:\\app\\cd.exe",
  trigger: "onlogon",
  location: null,
  justification: "schtasks /create /tn cd-autostart /tr C:\\app\\cd.exe /sc onlogon",
  reason: "Agent-originated persistence routed to explicit user review.",
};

beforeEach(() => {
  resolveCalls.length = 0;
  usePermissionStore.setState({ requests: [], security: null, standing: {} });
});

describe("host persistence review surfaces in the permission UI", () => {
  test("only a pending-review broker event becomes an actionable review", () => {
    expect(isPersistencePendingReviewEvent(brokerEvent)).toBe(true);
    // Audit-only outcomes (blocked / denied) are not turned into review cards.
    expect(
      isPersistencePendingReviewEvent({
        ...brokerEvent,
        decision: "blocked",
        disposition: "blocked",
      }),
    ).toBe(false);
    // A normal tool-permission prompt is not a persistence review.
    expect(
      isPersistencePendingReviewEvent({ type: "permissionRequested", requestId: "toolperm-1" }),
    ).toBe(false);
  });

  test("the review card shows the persistence kind and details, without scope options", () => {
    const request = toPersistenceReviewRequest(brokerEvent);
    expect(request.persistenceReview).toBe(true);

    const markup = renderToStaticMarkup(
      createElement(PermissionPromptCard, {
        activeRequest: request,
        respondToPermission: async () => undefined,
      }),
    );

    // The user can see WHAT KIND of persistence is being requested, plus details.
    expect(markup).toContain("Host persistence — Scheduled task");
    expect(markup).toContain("cd-autostart");
    expect(markup).toContain("C:\\app\\cd.exe");
    expect(markup).toContain("trigger: onlogon");
    expect(markup).toContain("agent-subprocess");
    // Persistence is approve/deny — the once/session/standing scope row is hidden.
    expect(markup).not.toContain("data-permission-scope");
  });

  test("approve and deny route through the broker resolve command", async () => {
    const request = toPersistenceReviewRequest(brokerEvent);

    usePermissionStore.setState({ requests: [request], security: null, standing: {} });
    await usePermissionStore.getState().respond(request.requestId, "allow");
    expect(resolveCalls).toEqual([{ requestId: "persist-1", approved: true }]);
    expect(usePermissionStore.getState().requests).toHaveLength(0);

    usePermissionStore.setState({ requests: [request], security: null, standing: {} });
    await usePermissionStore.getState().respond(request.requestId, "deny");
    expect(resolveCalls[1]).toEqual({ requestId: "persist-1", approved: false });
    expect(usePermissionStore.getState().requests).toHaveLength(0);
  });
});
