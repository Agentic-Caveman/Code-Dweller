import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { SecretVaultRecoveryBanner } from "./SecretVaultRecoveryBanner";

const ipc = vi.hoisted(() => ({ status: vi.fn(), recover: vi.fn() }));
vi.mock("../ipc/secretVaultRecovery", () => ({
  secretVaultRecoveryStatus: ipc.status,
  secretVaultRecoverIndex: ipc.recover,
}));

let renderer: ReactTestRenderer;
const mount = async () => { await act(async () => { renderer = create(<SecretVaultRecoveryBanner />); }); };

describe("secret vault recovery banner", () => {
  beforeEach(() => {
    vi.resetAllMocks();
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    ipc.status.mockResolvedValue({
      indexUntrusted: true,
      indexFingerprint: "sha-of-corrupt-index",
      encryptedStorePresent: true,
    });
  });
  afterEach(async () => { await act(async () => renderer?.unmount()); });

  test("requires explicit consent before resetting and attempts verified recovery first", async () => {
    ipc.status.mockResolvedValueOnce({
      indexUntrusted: true, indexFingerprint: "sha-of-corrupt-index", encryptedStorePresent: true,
    }).mockResolvedValueOnce({
      indexUntrusted: false, indexFingerprint: "sha-of-recovered-index", encryptedStorePresent: true,
    });
    ipc.recover.mockResolvedValue({
      recoveredHandles: 3, verifiedFromEncryptedStore: true, evidenceDirectory: "preserved-evidence",
    });
    await mount();
    expect(renderer.root.findByProps({ "data-vault-recover-unverified": "true" }).props.disabled).toBe(true);
    await act(async () => renderer.root.findByProps({ "data-vault-recover-verified": "true" }).props.onClick());
    expect(ipc.recover).toHaveBeenCalledWith("sha-of-corrupt-index", false);
    expect(JSON.stringify(renderer.toJSON())).toContain("Recovered 3 credential handles");
    expect(JSON.stringify(renderer.toJSON())).toContain("Secret vault recovery completed");
    expect(JSON.stringify(renderer.toJSON())).not.toContain("Secret vault recovery required");
    const panel = renderer.root.findByProps({ "data-secret-vault-recovery": "true" });
    expect(panel.props.className).toContain("bg-[var(--bg-elevated)]");
    expect(panel.props.className).toContain("top-16");
    expect(panel.props.className).not.toContain("bg-[var(--bg-primary)]");
    await act(async () => renderer.root.findByProps({ "data-vault-recovery-dismiss": "true" }).props.onClick());
    expect(renderer.toJSON()).toBeNull();
  });

  test("failed verified recovery leaves the index blocked until explicit reset", async () => {
    ipc.recover.mockRejectedValueOnce({ message: "encrypted store credential integrity validation failed" })
      .mockResolvedValueOnce({
        recoveredHandles: 0, verifiedFromEncryptedStore: false, evidenceDirectory: "preserved-evidence",
      });
    await mount();
    await act(async () => renderer.root.findByProps({ "data-vault-recover-verified": "true" }).props.onClick());
    expect(JSON.stringify(renderer.toJSON())).toContain("encrypted store credential integrity validation failed");
    await act(async () => renderer.root.findByProps({ "data-vault-confirm-reset": "true" }).props.onChange({target:{checked:true}}));
    await act(async () => renderer.root.findByProps({ "data-vault-recover-unverified": "true" }).props.onClick());
    expect(ipc.recover).toHaveBeenLastCalledWith("sha-of-corrupt-index", true);
  });

  test("does not show recovery UI for healthy indexes", async () => {
    ipc.status.mockResolvedValue({indexUntrusted:false,indexFingerprint:null,encryptedStorePresent:true});
    await mount();
    expect(renderer.toJSON()).toBeNull();
  });

  test("an unresolved notice can be dismissed without authorizing a reset", async () => {
    await mount();
    const dismiss = renderer.root.findByProps({ "data-vault-recovery-dismiss": "true" });
    expect(dismiss.props["aria-label"]).toBe("Dismiss secret vault recovery notice");
    await act(async () => dismiss.props.onClick());
    expect(renderer.toJSON()).toBeNull();
    expect(ipc.recover).not.toHaveBeenCalled();
  });

  test("successful recovery remains dismissible if status refresh fails", async () => {
    ipc.status.mockResolvedValueOnce({
      indexUntrusted: true, indexFingerprint: "sha-of-corrupt-index", encryptedStorePresent: true,
    }).mockRejectedValueOnce(new Error("status request disconnected"));
    ipc.recover.mockResolvedValue({
      recoveredHandles: 3, verifiedFromEncryptedStore: true, evidenceDirectory: "preserved-evidence",
    });
    await mount();
    await act(async () => renderer.root.findByProps({ "data-vault-recover-verified": "true" }).props.onClick());
    expect(JSON.stringify(renderer.toJSON())).toContain("Secret vault recovery completed");
    expect(JSON.stringify(renderer.toJSON())).not.toContain("Secret vault recovery required");
    await act(async () => renderer.root.findByProps({ "data-vault-recovery-dismiss": "true" }).props.onClick());
    expect(renderer.toJSON()).toBeNull();
  });
});
