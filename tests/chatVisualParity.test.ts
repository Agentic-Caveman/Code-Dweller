import { describe, expect, test } from "bun:test";
import { userMessageDisplay } from "../src/lib/chatMessageDisplay";


describe("Electron-parity scroll and user messages", () => {
  test("collapses user messages after 300 characters and expands to full content", () => {
    const content = `${"a".repeat(300)}tail`;

    expect(userMessageDisplay(content, false)).toEqual({
      text: "a".repeat(300),
      collapsible: true,
      collapsed: true,
    });
    expect(userMessageDisplay(content, true)).toEqual({
      text: content,
      collapsible: true,
      collapsed: false,
    });
    expect(userMessageDisplay("short", false)).toEqual({
      text: "short",
      collapsible: false,
      collapsed: false,
    });
  });
});
