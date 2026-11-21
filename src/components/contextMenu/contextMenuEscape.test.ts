import { expect, test, vi } from "vitest";
import { consumeContextMenuEscape } from "./contextMenuEscape";

test("Escape is consumed by the open menu and cannot close the underlying code modal", () => {
  const preventDefault = vi.fn();
  const stopImmediatePropagation = vi.fn();
  expect(consumeContextMenuEscape({ key: "Escape", preventDefault, stopImmediatePropagation })).toBe(true);
  expect(preventDefault).toHaveBeenCalledOnce();
  expect(stopImmediatePropagation).toHaveBeenCalledOnce();
});

test("other keys are not consumed by the context menu", () => {
  const preventDefault = vi.fn();
  const stopImmediatePropagation = vi.fn();
  expect(consumeContextMenuEscape({ key: "Tab", preventDefault, stopImmediatePropagation })).toBe(false);
  expect(preventDefault).not.toHaveBeenCalled();
  expect(stopImmediatePropagation).not.toHaveBeenCalled();
});
