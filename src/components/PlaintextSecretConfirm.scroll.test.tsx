import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { PlaintextSecretConfirm } from "./PlaintextSecretConfirm";

const requirements = {
  requestId: "secret-scroll-review",
  requiresSecondConfirmation: false,
  provider: "openai",
  firstWarning: "Review this possible secret",
};

let renderer: ReactTestRenderer | undefined;
let blur: ReturnType<typeof vi.fn>;
let onConfirm: ReturnType<typeof vi.fn>;
let onDeny: ReturnType<typeof vi.fn>;
let onNotSecret: ReturnType<typeof vi.fn>;

describe("secret-sharing approval scroll ownership", () => {
  beforeEach(async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    blur = vi.fn();
    onConfirm = vi.fn(() => expect(blur).toHaveBeenCalledTimes(1));
    onDeny = vi.fn(() => expect(blur).toHaveBeenCalledTimes(1));
    onNotSecret = vi.fn(() => expect(blur).toHaveBeenCalledTimes(1));
    class FocusedSecretButton {
      blur = blur;
      closest(selector: string) { return selector === "[data-plaintext-secret-confirm]" ? this : null; }
    }
    vi.stubGlobal("HTMLElement", FocusedSecretButton);
    vi.stubGlobal("document", {
      activeElement: new FocusedSecretButton(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    });
    await act(async () => {
      renderer = create(
        <PlaintextSecretConfirm
          open
          secretCount={1}
          step={1}
          requirements={requirements}
          locations={[{ kind: "high-entropy", line: 1, column: 1 }]}
          onConfirm={onConfirm}
          onDeny={onDeny}
          onNotSecret={onNotSecret}
        />,
      );
    });
  });

  afterEach(async () => {
    await act(async () => { renderer?.unmount(); });
    vi.unstubAllGlobals();
  });

  test.each([
    ["data-plaintext-secret-confirm-button", "confirm"],
    ["data-plaintext-secret-deny", "deny"],
    ["data-plaintext-not-secret", "not-secret"],
  ] as const)("%s releases focus before resolving", async (attribute, action) => {
    await act(async () => {
      renderer!.root.findByProps({ [attribute]: "true" }).props.onClick();
    });
    expect(blur).toHaveBeenCalledTimes(1);
    expect(onConfirm).toHaveBeenCalledTimes(action === "confirm" ? 1 : 0);
    expect(onDeny).toHaveBeenCalledTimes(action === "deny" ? 1 : 0);
    expect(onNotSecret).toHaveBeenCalledTimes(action === "not-secret" ? 1 : 0);
  });
});
