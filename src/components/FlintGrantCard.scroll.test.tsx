import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { FlintGrantCard } from "./FlintGrantCard";
import type { FlintCapabilityRequest } from "../ipc/flint";
import { useFlintCapabilityStore } from "../stores/flintCapabilityStore";

const ipc = vi.hoisted(() => ({
  grant: vi.fn(),
  reviewed: vi.fn(),
  deny: vi.fn(),
  dismiss: vi.fn(),
  preview: vi.fn(),
  listen: vi.fn(),
}));
vi.mock("../ipc/flint", () => ({
  flintCapabilityGrant: ipc.grant,
  flintCapabilityResolveReviewed: ipc.reviewed,
  flintCapabilityDenyAlways: ipc.deny,
  flintCapabilityDismiss: ipc.dismiss,
  flintCapabilityPreview: ipc.preview,
  listenFlintCapabilityRequests: ipc.listen,
  listenFlintCapabilityEnded: ipc.listen,
}));

const request: FlintCapabilityRequest = {
  command: "where",
  category: "other",
  risk: "process_execution",
  kind: "new",
  detail: "Validated executable on PATH",
  approvedPath: "C:\\Windows\\System32\\where.exe",
  candidatePath: "C:\\Windows\\System32\\where.exe",
  candidateSha256: "a".repeat(64),
  requestId: "flint-where-request",
};

let renderer: ReactTestRenderer | undefined;
let blur: ReturnType<typeof vi.fn>;

describe("Flint approval scroll ownership", () => {
  beforeEach(async () => {
    vi.resetAllMocks();
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    ipc.listen.mockResolvedValue(() => {});
    blur = vi.fn();
    class FocusedFlintButton {
      blur = blur;
      closest(selector: string) { return selector === "[data-flint-grant-card]" ? this : null; }
    }
    vi.stubGlobal("HTMLElement", FocusedFlintButton);
    vi.stubGlobal("document", { activeElement: new FocusedFlintButton() });
    ipc.reviewed.mockImplementation(async () => {
      expect(blur).toHaveBeenCalledTimes(1);
      return true;
    });
    useFlintCapabilityStore.setState({ requests: [{ ...request }] });
    await act(async () => { renderer = create(<FlintGrantCard />); });
  });

  afterEach(async () => {
    await act(async () => { renderer?.unmount(); });
    useFlintCapabilityStore.setState({ requests: [] });
    vi.unstubAllGlobals();
  });

  test("approving releases focus before resolving and closing the card", async () => {
    await act(async () => {
      renderer!.root.findByProps({ "data-flint-grant-path": true }).props.onClick();
    });
    expect(blur).toHaveBeenCalledTimes(1);
    expect(ipc.reviewed).toHaveBeenCalledWith(expect.objectContaining({ command: "where" }), "approve");
    expect(renderer!.toJSON()).toBeNull();
  });

  test("dismissing releases focus before closing the card", async () => {
    await act(async () => {
      renderer!.root.findByProps({ "data-flint-grant-dismiss": true }).props.onClick();
    });
    expect(blur).toHaveBeenCalledTimes(1);
    expect(ipc.reviewed).toHaveBeenCalledWith(expect.objectContaining({ command: "where" }), "dismiss");
    expect(renderer!.toJSON()).toBeNull();
  });

  test("denying releases focus before closing the card", async () => {
    await act(async () => {
      renderer!.root.findByProps({ "data-flint-grant-deny-open": true }).props.onClick();
    });
    await act(async () => {
      renderer!.root.findByProps({ "data-flint-grant-deny": true }).props.onClick();
    });
    expect(blur).toHaveBeenCalledTimes(1);
    expect(ipc.reviewed).toHaveBeenCalledWith(expect.objectContaining({ command: "where" }), "deny", "");
    expect(renderer!.toJSON()).toBeNull();
  });
});
