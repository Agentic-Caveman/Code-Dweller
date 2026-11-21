import TestRenderer, { act } from "react-test-renderer";
import { beforeEach, expect, test, vi } from "vitest";
import { NativeComposerMenu, nativeComposerMenuAnchor } from "./NativeComposerMenu";
import { displayNativeMenuLabel, isComposerContextTarget, type NativeComposerRequest } from "./composerNativeTypes";

beforeEach(() => vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true));

test("only composer descendants qualify for the native WebView2 editing menu", () => {
  const composerChild = { closest: (selector: string) => selector === "[data-chat-composer='true']" ? {} : null };
  const otherInput = { closest: () => null };
  expect(isComposerContextTarget(composerChild as unknown as EventTarget)).toBe(true);
  expect(isComposerContextTarget(otherInput as unknown as EventTarget)).toBe(false);
  expect(isComposerContextTarget(null)).toBe(false);
});

test("native accelerator markers are removed without damaging literal ampersands", () => {
  expect(displayNativeMenuLabel("Cu&t")).toBe("Cut");
  expect(displayNativeMenuLabel("&Copy")).toBe("Copy");
  expect(displayNativeMenuLabel("P&aste as plain text")).toBe("Paste as plain text");
  expect(displayNativeMenuLabel("R&&D &Tools")).toBe("R&D Tools");
});

test("composer menu flips next to a low cursor instead of clamping to a zoom-scaled viewport", () => {
  const viewport = { width: 1145, height: 759 };
  const menu = { width: 240, height: 455 };
  // In the reported screenshot the cursor was at y ~595; the previous code
  // treated a smaller visualViewport.height as the rendered browser height
  // and placed the menu at the TOP of the window.
  expect(nativeComposerMenuAnchor({ x: 30, y: 595 }, menu, viewport))
    .toEqual({ x: 34, y: 136 });
  expect(nativeComposerMenuAnchor({ x: 1100, y: 100 }, menu, viewport))
    .toEqual({ x: 856, y: 104 });
  expect(nativeComposerMenuAnchor({ x: 30, y: 25 }, menu, viewport))
    .toEqual({ x: 34, y: 29 });
});

test("Code Dweller's styled menu dispatches WebView2's original command IDs and nested items", async () => {
  const onSelect = vi.fn();
  const onClose = vi.fn();
  const request: NativeComposerRequest = {
    id: 31,
    items: [
      { id: 100, name: "emoji", label: "Emoji", shortcut: "Win+Period", kind: "command", enabled: true, checked: false, children: [] },
      { id: 101, name: "undo", label: "Undo", shortcut: "Ctrl+Z", kind: "command", enabled: false, checked: false, children: [] },
      { id: 102, name: "pasteAndMatchStyle", label: "P&aste as plain text", shortcut: "Ctrl+Shift+V", kind: "command", enabled: true, checked: false, children: [] },
      { id: -1, name: "other", label: "", shortcut: "", kind: "separator", enabled: true, checked: false, children: [] },
      { id: -1, name: "moreTools", label: "More too&ls", shortcut: "", kind: "submenu", enabled: true, checked: false, children: [
        { id: 207, name: "inspectElement", label: "I&nspect", shortcut: "", kind: "command", enabled: true, checked: false, children: [] },
      ] },
    ],
  };
  let renderer!: TestRenderer.ReactTestRenderer;
  await act(async () => { renderer = TestRenderer.create(
    <NativeComposerMenu request={request} point={{ x: 40, y: 60 }} onSelect={onSelect} onClose={onClose} />,
  ); });
  expect(renderer.root.findAllByProps({ "data-context-menu-target": "native-composer" })).toHaveLength(1);
  const disabled = renderer.root.findByProps({ "data-native-command-id": 101 });
  expect(disabled.props.disabled).toBe(true);
  expect(renderer.root.findByProps({ "data-native-command-id": 102 }).findAllByType("span")
    .some((span) => span.props.children === "Paste as plain text")).toBe(true);
  await act(async () => renderer.root.findByProps({ "data-native-command-id": 102 }).props.onClick());
  expect(onSelect).toHaveBeenCalledExactlyOnceWith(102);
  await act(async () => renderer.root.findByProps({ "data-native-submenu": 4 }).props.onClick());
  await act(async () => renderer.root.findByProps({ "data-native-command-id": 207 }).props.onClick());
  expect(onSelect).toHaveBeenLastCalledWith(207);
  expect(onClose).not.toHaveBeenCalled();
});
