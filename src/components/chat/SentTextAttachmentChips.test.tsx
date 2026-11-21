import { act, createElement } from "react";
import TestRenderer from "react-test-renderer";
import { describe, expect, test } from "bun:test";
import type { SmartPasteAttachment } from "../../stores/chatHistoryStore";
import { SentTextAttachmentChips } from "./SentTextAttachmentChips";
import { generateSmartPasteFilename } from "../../stores/chatHistoryStore";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const pasted: SmartPasteAttachment = {
  id: "pasted", filename: "auto-generated.txt", sourceKind: "paste", text: "The user wants an explanation of why two requests were sent.",
  characterCount: 60, mode: "context", createdAt: 1,
};
const document: SmartPasteAttachment = {
  id: "document", filename: "CODEBASE_KNOWLEDGE.md", sourceKind: "file", text: "Hidden file body",
  characterCount: 16, mode: "context", createdAt: 2,
};
const summarized: SmartPasteAttachment = {
  id: "summary", filename: "pasted-log.txt", sourceKind: "paste", text: "Full original log",
  summary: "## Summary\nCaptured a CUDA issue", characterCount: 17, mode: "summary", createdAt: 3,
};
const image: SmartPasteAttachment = {
  id: "image", filename: "screenshot.png", text: "", characterCount: 0, mode: "context", createdAt: 4,
  kind: "image", imageBase64: "ABC",
};
const legacyPaste: SmartPasteAttachment = {
  id: "legacy-paste", filename: generateSmartPasteFilename("Legacy pasted paragraph about CUDA deadlock."),
  text: "Legacy pasted paragraph about CUDA deadlock.", characterCount: 44,
  mode: "context", createdAt: 5,
};

describe("sent document/text attachment tiles", () => {
  test("renders compact 136px thumbnails like images, never the old full-width bars", async () => {
    const opened: string[] = [];
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => { renderer = TestRenderer.create(createElement(SentTextAttachmentChips, {
      attachments: [pasted, document, summarized, image],
      onPreview: (attachment: SmartPasteAttachment) => opened.push(attachment.id),
    })); });
    const tiles = renderer.root.findAll((node) => node.props["data-smart-paste-timeline-card"] != null);
    expect(tiles).toHaveLength(3);
    for (const tile of tiles) {
      expect(tile.props.className).toContain("h-[136px]");
      expect(tile.props.className).toContain("w-[136px]");
      expect(tile.props.className).not.toContain("w-full");
    }
    expect(renderer.root.findAllByProps({ "data-sent-document-name": true }).map((node) => node.children.join("")))
      .toEqual(["CODEBASE_KNOWLEDGE.md"]);
    const excerpts = renderer.root.findAllByProps({ "data-sent-text-excerpt": true }).map((node) => node.children.join(""));
    expect(excerpts[0]).toContain("The user wants");
    expect(excerpts[1]).toContain("Captured a CUDA issue");
    expect(excerpts.join(" ")).not.toContain("Hidden file body");
    await act(async () => tiles[1]!.props.onClick());
    expect(opened).toEqual(["document"]);
    await act(async () => renderer.unmount());
  });

  test("does not create a document row for an image-only message", async () => {
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => { renderer = TestRenderer.create(createElement(SentTextAttachmentChips, {
      attachments: [image], onPreview: () => undefined,
    })); });
    expect(renderer.toJSON()).toBeNull();
    await act(async () => renderer.unmount());
  });

  test("recognizes existing sent pastes without sourceKind, without misclassifying explicit files", async () => {
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => { renderer = TestRenderer.create(createElement(SentTextAttachmentChips, {
      attachments: [legacyPaste, document], onPreview: () => undefined,
    })); });
    expect(renderer.root.findAllByProps({ "data-sent-text-excerpt": true })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ "data-sent-document-name": true })).toHaveLength(1);
    await act(async () => renderer.unmount());
  });
});
