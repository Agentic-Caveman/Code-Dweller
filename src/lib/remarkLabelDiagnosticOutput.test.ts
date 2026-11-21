import { describe, expect, it } from "vitest";
import { remarkLabelDiagnosticOutput } from "./remarkLabelDiagnosticOutput";

const label = remarkLabelDiagnosticOutput();

describe("diagnostic output presentation", () => {
  it("labels an untyped Rust assertion while preserving the original text", () => {
    const value = "assertion `left == right` failed\n left: 0\n right: 7";
    const root = { type: "root", children: [{ type: "code", value }] };
    label(root);
    expect(root.children[0]).toEqual({ type: "code", lang: "test-output", value });
  });

  it("labels a known panic in a text block but never claims it is Rust source", () => {
    const root = { type: "root", children: [
      { type: "code", lang: "text", value: "called `Result::unwrap_err()` on an `Ok` value: Object { status: 502 }" },
    ] };
    label(root);
    expect(root.children[0].lang).toBe("test-output");
  });

  it("leaves Rust and TypeScript source fences and ordinary plain text untouched", () => {
    const root = { type: "root", children: [
      { type: "code", lang: "rust", value: "assertion `left == right` failed" },
      { type: "code", lang: "typescript", value: "const code = 42;" },
      { type: "code", value: "a plain output log" },
    ] };
    label(root);
    expect(root.children.map((node) => node.lang)).toEqual(["rust", "typescript", undefined]);
  });
});
