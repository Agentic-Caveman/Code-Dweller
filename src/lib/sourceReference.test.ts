import { describe, expect, test } from "bun:test";
import { CITATION_BASE_ORIGIN, parseSourceReference } from "./sourceReference";

describe("assistant source references", () => {
  test("splits a Windows file citation from its line number", () => {
    expect(parseSourceReference("E:/repo/src/App.tsx:4497")).toEqual({
      path: "E:/repo/src/App.tsx",
      lineStart: 4497,
      lineEnd: 4497,
    });
  });

  test("accepts GitHub-style line ranges and web citations", () => {
    expect(parseSourceReference("src/App.tsx#L10-L18")).toEqual({
      path: "src/App.tsx",
      lineStart: 10,
      lineEnd: 18,
    });
    expect(parseSourceReference("https://example.test/docs#section")).toEqual({
      url: "https://example.test/docs#section",
    });
  });

  test("unwraps the base the markdown hardening step resolves citations against", () => {
    // What harden hands back for a bare `src-tauri/...` citation: it does not
    // count that as path-relative, so it returns the resolved absolute URL.
    expect(parseSourceReference(`${CITATION_BASE_ORIGIN}/src-tauri/src/parser_profiles.rs:474-505`)).toEqual({
      path: "src-tauri/src/parser_profiles.rs",
      lineStart: 474,
      lineEnd: 505,
    });
  });

  test("a real web citation is still a web citation", () => {
    // The base is only ever consulted for links that cannot parse alone, so an
    // absolute URL must keep reading as one rather than becoming a file path.
    expect(parseSourceReference("https://example.test/a/b.ts:12")).toEqual({
      url: "https://example.test/a/b.ts:12",
    });
  });

  test("does not treat a directory or ordinary prose as a source", () => {
    expect(parseSourceReference("E:/repo/src")).toBeNull();
    expect(parseSourceReference("run_command")).toBeNull();
    expect(parseSourceReference("javascript:alert(1).md")).toBeNull();
    expect(parseSourceReference("data:text/plain,report.md")).toBeNull();
  });
});
