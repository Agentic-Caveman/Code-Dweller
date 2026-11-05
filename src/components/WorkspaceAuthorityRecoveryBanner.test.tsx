import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { WorkspaceAuthorityRecoveryBanner } from "./WorkspaceAuthorityRecoveryBanner";

const mocks = vi.hoisted(() => ({
  focused: vi.fn(), preview: vi.fn(), recover: vi.fn(),
}));
vi.mock("../stores/surfaceFocusStore", () => ({ useFocusedSessionId: mocks.focused }));
vi.mock("../ipc/sessions", () => ({
  workspaceAuthorityRecoveryPreview: mocks.preview,
  workspaceAuthorityRecoverMain: mocks.recover,
}));

let renderer: ReactTestRenderer;
async function mount() {
  await act(async () => { renderer = create(<WorkspaceAuthorityRecoveryBanner />); });
}

const recoverable = {
  sessionId: "sess-owner",
  damagedWorkspaceId: "workspace-damaged",
  sourceRoot: "E:\\original-project",
  expectedEvidenceSha256: "original-file-hash",
  scope: null,
  recoveryKind: "main_direct",
};

describe("workspace authority recovery banner", () => {
  beforeEach(() => {
    vi.resetAllMocks();
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    mocks.focused.mockReturnValue("sess-owner");
    mocks.preview.mockResolvedValue(recoverable);
  });
  afterEach(async () => { await act(async () => { renderer?.unmount(); }); });

  test("explicit action passes pinned evidence, preserves scope and displays success", async () => {
    mocks.recover.mockResolvedValue({
      damagedWorkspaceId: recoverable.damagedWorkspaceId,
      replacementWorkspace: { workspaceId: "workspace-new", incarnation: "inc-new" },
      originalSha256: recoverable.expectedEvidenceSha256,
      evidenceDirectory: "E:\\preserved-evidence",
    });
    await mount();
    expect(mocks.preview).toHaveBeenCalledWith("sess-owner");
    expect(mocks.recover).not.toHaveBeenCalled();
    const panel = renderer.root.findByProps({ "data-workspace-authority-recovery": "true" });
    expect(panel.props.className).toContain("bg-[var(--bg-elevated)]");
    await act(async () => renderer.root.findByProps({ "data-workspace-recovery-confirm": "true" }).props.onClick());
    expect(mocks.recover).toHaveBeenCalledWith(recoverable);
    expect(JSON.stringify(renderer.toJSON())).toContain("Workspace authority renewed");
    expect(JSON.stringify(renderer.toJSON())).not.toContain("Old execution permits");
    await act(async () => renderer.root.findByProps({ "data-workspace-recovery-dismiss": "true" }).props.onClick());
    expect(renderer.toJSON()).toBeNull();
  });

  test("failure leaves incident visible with actual backend error", async () => {
    mocks.recover.mockRejectedValue({ message: "workspace evidence changed during backup" });
    await mount();
    await act(async () => renderer.root.findByProps({ "data-workspace-recovery-confirm": "true" }).props.onClick());
    expect(JSON.stringify(renderer.toJSON())).toContain("workspace evidence changed during backup");
    expect(JSON.stringify(renderer.toJSON())).toContain("Workspace record recovery available");
  });

  test("healthy or unprovable workspaces receive no recovery control", async () => {
    mocks.preview.mockResolvedValue(null);
    await mount();
    expect(renderer.toJSON()).toBeNull();
    expect(mocks.recover).not.toHaveBeenCalled();
  });
});
