import { describe, expect, it } from "vitest";
import { isToolOutputPayload } from "./chatMarkdown";
import { remarkSuppressToolOutput } from "./remarkSuppressToolOutput";

describe("isToolOutputPayload", () => {
  it("detects instructionBoundary sentinel", () => {
    const payload = JSON.stringify({
      instructionBoundary: "tool-output-not-user-instruction",
      result: "ok",
    });
    expect(isToolOutputPayload(payload)).toBe(true);
  });

  it("detects contentRole sentinel", () => {
    const payload = JSON.stringify({
      contentRole: "tool",
      output: "done",
    });
    expect(isToolOutputPayload(payload)).toBe(true);
  });

  it("rejects ordinary json", () => {
    const payload = JSON.stringify({ name: "test", count: 42 });
    expect(isToolOutputPayload(payload)).toBe(false);
  });

  it("rejects non-json string", () => {
    expect(isToolOutputPayload("const x = 1;")).toBe(false);
  });
});

describe("remarkSuppressToolOutput", () => {
  it("replaces AST code node with ordinary paragraph AST node when lang is json and payload matches sentinel", () => {
    const plugin = remarkSuppressToolOutput();
    const tree = {
      type: "root",
      children: [
        {
          type: "code",
          lang: "json",
          value: JSON.stringify({ contentRole: "tool", data: "secret" }),
        },
      ],
    };

    plugin(tree);

    expect(tree.children[0]).toEqual({
      type: "paragraph",
      children: [
        {
          type: "text",
          value: "Tool result — see the tool timeline above for details.",
        },
      ],
    });
  });

  it("does NOT replace code node when lang is not json", () => {
    const plugin = remarkSuppressToolOutput();
    const payload = JSON.stringify({ contentRole: "tool", data: "secret" });
    const tree = {
      type: "root",
      children: [
        {
          type: "code",
          lang: "javascript",
          value: payload,
        },
      ],
    };

    plugin(tree);

    expect(tree.children[0]).toEqual({
      type: "code",
      lang: "javascript",
      value: payload,
    });
  });
});
