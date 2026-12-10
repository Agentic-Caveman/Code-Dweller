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

  test("recognizes explicit local paths without treating ordinary prose as a source", () => {
    expect(parseSourceReference("E:/repo/src")?.path).toBe("E:/repo/src");
    expect(parseSourceReference("C:\\Users\\sampleuser\\.cache")?.path).toBe("C:\\Users\\sampleuser\\.cache");
    expect(parseSourceReference("src", true)?.path).toBe("src");
    expect(parseSourceReference("file:///C:/Users/sampleuser/.cache")?.path).toBe("C:/Users/sampleuser/.cache");
    expect(parseSourceReference("run_command")).toBeNull();
    expect(parseSourceReference("javascript:alert(1).md")).toBeNull();
    expect(parseSourceReference("data:text/plain,report.md")).toBeNull();
  });

  test("proxy assignments, URL ports and CLI arguments are not file citations", () => {
    for (const value of [
      "http_proxy = http://127.0.0.1",
      "https_proxy = http://127.0.0.1",
      "http_proxy = http://127.0.0.1:62351",
      "https_proxy = http://127.0.0.1:62351",
      "HTTP_PROXY=http://127.0.0.1:62351",
      "http_proxy=http://127.0.0.1:62351",
      "--config=src/App.tsx",
      "--source src/App.tsx",
      "RUN_MODE = src/App.tsx",
      "127.0.0.1:62351",
    ]) {
      expect(parseSourceReference(value)).toBeNull();
    }
    expect(parseSourceReference("http://127.0.0.1:62351")).toEqual({ url: "http://127.0.0.1:62351" });
    expect(parseSourceReference("https://example.test:62351/docs")).toEqual({ url: "https://example.test:62351/docs" });
  });

  test("keeps genuine citations with spaces, dots and paths in both styles", () => {
    expect(parseSourceReference("src/flint/http.rs:585")).toEqual({ path: "src/flint/http.rs", lineStart: 585, lineEnd: 585 });
    expect(parseSourceReference("E:/project with spaces/src/my.file-name_1.tsx:10-18")).toEqual({
      path: "E:/project with spaces/src/my.file-name_1.tsx", lineStart: 10, lineEnd: 18,
    });
    expect(parseSourceReference("docs/launch%20notes.md#L4-L8")).toEqual({
      path: "docs/launch notes.md", lineStart: 4, lineEnd: 8,
    });
    expect(parseSourceReference("docs/archive.7z")).toEqual({ path: "docs/archive.7z", lineStart: undefined, lineEnd: undefined });
  });
});
