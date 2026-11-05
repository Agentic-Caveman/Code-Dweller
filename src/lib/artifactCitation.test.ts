import { describe, expect, test } from "bun:test";
import { resolveArtifactCitation } from "./artifactCitation";
import { CITATION_BASE_ORIGIN } from "./sourceReference";

const REPORT = String.raw`E:\code_dweller_tauri_dev\the_cave\comparison.md`;

describe("file citations from artifact markdown", () => {
  test("resolves the encoded README line citation from the real report", () => {
    expect(resolveArtifactCitation(
      `${CITATION_BASE_ORIGIN}/..%2FREADME.md%23L47-L62`, REPORT,
    )).toEqual({ path: "E:/code_dweller_tauri_dev/README.md", lineStart: 47, lineEnd: 62 });
  });

  test("decodes spaces in an adjacent project document", () => {
    expect(resolveArtifactCitation(
      `${CITATION_BASE_ORIGIN}/..%2FCode%20Dweller%2Fdev_docs%2FAgentProtocol.md%23L55-L65`,
      REPORT,
    )).toEqual({ path: "E:/code_dweller_tauri_dev/Code Dweller/dev_docs/AgentProtocol.md", lineStart: 55, lineEnd: 65 });
  });

  test("real web citations stay web links", () => {
    expect(resolveArtifactCitation("https://docs.example.com/agents#citation", REPORT))
      .toEqual({ url: "https://docs.example.com/agents#citation" });
  });

  test("an attempt to traverse above the drive root is never resolved", () => {
    expect(resolveArtifactCitation("../../../../outside.md", REPORT)).toBeNull();
  });

  test("invalid schemes never become local file links", () => {
    expect(resolveArtifactCitation("javascript:alert(1).md", REPORT)).toBeNull();
  });
});
