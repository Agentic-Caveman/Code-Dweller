import { expect, test } from "vitest";
import { shouldRefreshSubscriptionCatalog } from "./useSubscription";

test("background catalog discovery skips disconnected and reauthorization-required accounts", () => {
  expect(shouldRefreshSubscriptionCatalog(null)).toBe(false);
  expect(shouldRefreshSubscriptionCatalog({ connected: false, pendingAuth: false, needsReauth: true })).toBe(false);
  expect(shouldRefreshSubscriptionCatalog({ connected: false, pendingAuth: true, needsReauth: false })).toBe(false);
  expect(shouldRefreshSubscriptionCatalog({ connected: true, pendingAuth: false, needsReauth: false })).toBe(true);
});
