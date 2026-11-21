import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { PermissionPromptCard } from "./PermissionPrompt";
import type { PermissionRequestEvent } from "../stores/permissionStore";

const request = {
  type: "permissionRequested",
  requestId: "permission-scroll-review",
  sessionId: "session-scroll-review",
  actionType: "read",
  actionClass: "read",
  description: "Read project instructions",
  toolName: "read_file",
  actionLabel: "Read instructions",
  userFacingTitle: "Read instructions",
  userFacingRisk: "Normal read-only access",
  targetView: { summary: "Project instructions", path: "C:\\repo\\AGENTS.md" },
  agentIntentAvailable: true,
  agentIntentText: "Review the requested file",
  protectedBoundary: false,
  standingGrant: { label: "Read file", command: null, cwd: null },
} as PermissionRequestEvent;

let renderer: ReactTestRenderer | undefined;
let blur: ReturnType<typeof vi.fn>;
let respond: ReturnType<typeof vi.fn>;

describe("ordinary, delegated-run, and embedded Git permissions", () => {
  beforeEach(async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    blur = vi.fn();
    respond = vi.fn(async () => { expect(blur).toHaveBeenCalledTimes(1); });
    class FocusedPermissionButton {
      blur = blur;
      closest(selector: string) { return selector === "[data-permission-prompt]" ? this : null; }
    }
    vi.stubGlobal("HTMLElement", FocusedPermissionButton);
    vi.stubGlobal("document", { activeElement: new FocusedPermissionButton() });
    await act(async () => {
      renderer = create(<PermissionPromptCard activeRequest={request} respondToPermission={respond} />);
    });
  });

  afterEach(async () => {
    await act(async () => renderer?.unmount());
    vi.unstubAllGlobals();
  });

  test.each([
    ["data-permission-allow", "allow"],
    ["data-permission-allow-session", "session"],
    ["data-permission-deny", "deny"],
  ] as const)("%s releases focus before responding", async (attribute, decision) => {
    await act(async () => {
      renderer!.root.findByProps({ [attribute]: true }).props.onClick();
    });
    expect(respond).toHaveBeenCalledWith(request.requestId, decision, undefined);
  });
});
