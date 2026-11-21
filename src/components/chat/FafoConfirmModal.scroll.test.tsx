import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { FafoConfirmModal } from "./PermissionsChip";

vi.mock("react-dom", async (importOriginal) => ({
  ...(await importOriginal<typeof import("react-dom")>()),
  createPortal: (children: unknown) => children,
}));

let renderer: ReactTestRenderer | undefined;
let blur: ReturnType<typeof vi.fn>;
let confirm: ReturnType<typeof vi.fn>;
let cancel: ReturnType<typeof vi.fn>;

describe("FAFO confirmation scroll ownership", () => {
  beforeEach(async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    blur = vi.fn();
    confirm = vi.fn(() => expect(blur).toHaveBeenCalledTimes(1));
    cancel = vi.fn(() => expect(blur).toHaveBeenCalledTimes(1));
    class FocusedFafoButton {
      blur = blur;
      closest(selector: string) { return selector === '[data-fafo-confirm="true"]' ? this : null; }
    }
    vi.stubGlobal("HTMLElement", FocusedFafoButton);
    vi.stubGlobal("document", { activeElement: new FocusedFafoButton(), body: {} });
    await act(async () => {
      renderer = create(<FafoConfirmModal agentName="Caveman" onConfirm={confirm} onCancel={cancel} />);
    });
  });

  afterEach(async () => {
    await act(async () => renderer?.unmount());
    vi.unstubAllGlobals();
  });

  test.each([
    ["data-fafo-confirm", "confirm"],
    ["data-fafo-cancel", "cancel"],
  ] as const)("%s releases focus before closing", async (attribute, action) => {
    await act(async () => {
      renderer!.root.findByProps({ [attribute]: true }).props.onClick();
    });
    expect(confirm).toHaveBeenCalledTimes(action === "confirm" ? 1 : 0);
    expect(cancel).toHaveBeenCalledTimes(action === "cancel" ? 1 : 0);
  });
});
