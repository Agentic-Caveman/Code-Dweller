import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { SecurityTamperBanner } from "./SecurityTamperBanner";

const ipc = vi.hoisted(() => ({
  autonomousState: vi.fn(),
  autonomousAcknowledge: vi.fn(),
  autonomousOptions: vi.fn(),
  autonomousResolve: vi.fn(),
  permissionState: vi.fn(),
  permissionAcknowledge: vi.fn(),
  listen: vi.fn(),
}));
vi.mock("../ipc/autonomous", () => ({
  autonomousGetSecurityState: ipc.autonomousState,
  autonomousAcknowledgeTamper: ipc.autonomousAcknowledge,
  autonomousGetActionLogRecoveryOptions: ipc.autonomousOptions,
  autonomousResolveActionLogIncident: ipc.autonomousResolve,
}));
vi.mock("../ipc/permissions", () => ({
  permissionGetState: ipc.permissionState,
  permissionAcknowledgeTamper: ipc.permissionAcknowledge,
}));
vi.mock("../ipc/executionStream", () => ({ listenExecutionEvents: ipc.listen }));

let renderer: ReactTestRenderer;
async function mount() {
  await act(async () => { renderer = create(<SecurityTamperBanner />); });
}

describe("security tamper banner actions", () => {
  beforeEach(() => {
    vi.resetAllMocks();
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    ipc.permissionState.mockResolvedValue({ security: { degraded: false, tamperActive: false } });
    ipc.autonomousState.mockResolvedValue({
      tamperActive: true,
      source: "action-log",
      detail: "Action-log incident requires verification before acknowledgement.",
      requiresAcknowledgement: true,
    });
    ipc.listen.mockResolvedValue(() => {});
    ipc.autonomousOptions.mockResolvedValue({ incidentId: "incident-123", recoveryRequired: true });
  });
  afterEach(async () => { await act(async () => renderer?.unmount()); });

  test("shows a rejected acknowledgement instead of silently leaving the banner stuck", async () => {
    ipc.autonomousAcknowledge.mockRejectedValue({ code: "AUTONOMOUS_FAILED", message: "fresh action-log chain head is missing; not acknowledging" });
    await mount();
    await act(async () => renderer.root.findByProps({ "data-security-tamper-acknowledge": "true" }).props.onClick());
    expect(JSON.stringify(renderer.toJSON())).toContain("fresh action-log chain head is missing");
    expect(renderer.root.findByProps({ "data-security-tamper-acknowledge": "true" }).props.disabled).toBe(false);
  });

  test("keeps verification failure visible until a repaired acknowledgement succeeds", async () => {
    ipc.autonomousAcknowledge
      .mockRejectedValueOnce({ message: "verification record missing" })
      .mockResolvedValueOnce({ tamperActive: false, requiresAcknowledgement: false });
    await mount();
    await act(async () => renderer.root.findByProps({ "data-security-tamper-acknowledge": "true" }).props.onClick());
    expect(JSON.stringify(renderer.toJSON())).toContain("verification record missing");
    expect(renderer.root.findAllByProps({ "data-security-tamper-dismiss": "true" })).toHaveLength(0);
    await act(async () => renderer.root.findByProps({ "data-security-tamper-acknowledge": "true" }).props.onClick());
    expect(renderer.toJSON()).toBeNull();
    expect(ipc.autonomousAcknowledge).toHaveBeenCalledTimes(2);
  });

  test("still closes after a successfully verified acknowledgement", async () => {
    ipc.autonomousAcknowledge.mockResolvedValue({ tamperActive: false, requiresAcknowledgement: false });
    await mount();
    await act(async () => renderer.root.findByProps({ "data-security-tamper-acknowledge": "true" }).props.onClick());
    expect(renderer.toJSON()).toBeNull();
  });

  test("a pending acknowledgement cannot dismiss a newer security incident", async () => {
    let finish!: (value: { tamperActive: boolean; requiresAcknowledgement: boolean }) => void;
    ipc.autonomousAcknowledge.mockReturnValue(new Promise((resolve) => { finish = resolve; }));
    await mount();
    await act(async () => renderer.root.findByProps({ "data-security-tamper-acknowledge": "true" }).props.onClick());
    expect(renderer.root.findByProps({ "data-security-tamper-acknowledge": "true" }).props.disabled).toBe(true);
    await act(async () => ipc.listen.mock.calls[0][0]({
      type: "securityTamperDetected",
      source: "permission-broker",
      detail: "New permission broker integrity failure",
      requiresAcknowledgement: true,
    }));
    await act(async () => finish({ tamperActive: false, requiresAcknowledgement: false }));
    expect(JSON.stringify(renderer.toJSON())).toContain("New permission broker integrity failure");
  });

  test("recovery offers verification first and explicitly gates unverified rollover", async () => {
    ipc.autonomousResolve.mockResolvedValue({
      tamperActive: true,
      source: "action-log",
      detail: "Quarantined damaged log; recovery ready",
      requiresAcknowledgement: true,
    });
    await mount();
    await act(async () => renderer.root.findByProps({ "data-security-tamper-resolve": "true" }).props.onClick());
    expect(ipc.autonomousOptions).toHaveBeenCalledTimes(1);
    const unverified = renderer.root.findByProps({ "data-security-tamper-recover-unverified": "true" });
    expect(unverified.props.disabled).toBe(true);
    await act(async () => renderer.root.findByProps({ "data-security-tamper-recover-verified": "true" }).props.onClick());
    expect(ipc.autonomousResolve).toHaveBeenCalledWith("incident-123", false);
    expect(JSON.stringify(renderer.toJSON())).toContain("Recovery is already prepared");
    expect(JSON.stringify(renderer.toJSON())).toContain("Verify & acknowledge");
  });

  test("unverified rollover requires a separate checked admission of missing history verification", async () => {
    ipc.autonomousResolve
      .mockRejectedValueOnce({ message: "valid log prefix does not exactly match the protected anchor" })
      .mockResolvedValueOnce({ tamperActive: true, source: "action-log", detail: "Recovered", requiresAcknowledgement: true });
    await mount();
    await act(async () => renderer.root.findByProps({ "data-security-tamper-resolve": "true" }).props.onClick());
    await act(async () => renderer.root.findByProps({ "data-security-tamper-recover-verified": "true" }).props.onClick());
    expect(JSON.stringify(renderer.toJSON())).toContain("valid log prefix does not exactly match");
    expect(renderer.root.findByProps({ "data-security-tamper-recover-unverified": "true" }).props.disabled).toBe(true);
    await act(async () => renderer.root.findByProps({ "data-security-tamper-unverified-confirm": "true" }).props.onChange({ target: { checked: true } }));
    await act(async () => renderer.root.findByProps({ "data-security-tamper-recover-unverified": "true" }).props.onClick());
    expect(ipc.autonomousResolve).toHaveBeenLastCalledWith("incident-123", true);
  });
});
