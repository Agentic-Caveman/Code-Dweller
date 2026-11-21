import { afterEach, describe, expect, test, vi } from "vitest";
import { releaseOverlayFocus } from "./overlayFocus";

afterEach(() => vi.unstubAllGlobals());

describe("approval overlay focus", () => {
  class FakeElement {
    blur = vi.fn();
    constructor(private owner: string) {}
    closest(selector: string) { return selector === this.owner ? this : null; }
  }

  test("releases only the focused control inside the settling overlay", () => {
    const focused = new FakeElement("[data-flint-grant-card]");
    vi.stubGlobal("HTMLElement", FakeElement);
    vi.stubGlobal("document", { activeElement: focused });
    releaseOverlayFocus("[data-flint-grant-card]");
    expect(focused.blur).toHaveBeenCalledTimes(1);
  });

  test("does not blur a different approval card or the chat input", () => {
    const chatInput = new FakeElement("[data-chat-composer]");
    vi.stubGlobal("HTMLElement", FakeElement);
    vi.stubGlobal("document", { activeElement: chatInput });
    releaseOverlayFocus("[data-permission-prompt]");
    expect(chatInput.blur).not.toHaveBeenCalled();
  });

  test("is harmless when no browser document is available", () => {
    vi.stubGlobal("document", undefined);
    expect(() => releaseOverlayFocus("[data-flint-grant-card]")).not.toThrow();
  });
});
