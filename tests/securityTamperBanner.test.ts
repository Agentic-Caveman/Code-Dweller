import { describe, expect, test } from "bun:test";
import { brokerTamperBannerStateFromSecurity } from "../src/components/SecurityTamperBanner";
import type { PermissionSecurityState } from "../src/ipc/permissions";

describe("permission broker tamper banner state", () => {
  test("dismisses after acknowledgement returns healthy recovered broker state", () => {
    const security: PermissionSecurityState = {
      mode: "healthy",
      degraded: false,
      degradedReason: null,
      tamperActive: false,
      acknowledged: true,
    };

    expect(brokerTamperBannerStateFromSecurity(security)).toBeNull();
  });

  test("keeps recovery failure visible with the broker degraded reason", () => {
    const security: PermissionSecurityState = {
      mode: "degraded",
      degraded: true,
      degradedReason: "permission store recovery failed: verify replacement store",
      tamperActive: true,
      reasonCode: "permission-store-recovery-failed",
      acknowledged: false,
    };

    expect(brokerTamperBannerStateFromSecurity(security)).toEqual({
      tamperActive: true,
      source: "permission-broker",
      detail: "permission store recovery failed: verify replacement store",
      requiresAcknowledgement: true,
    });
  });
});
