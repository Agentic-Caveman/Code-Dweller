import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { SmartPasteTextPreview } from "../components/chat/SmartPasteTextPreview";
import MarkdownViewRenderer from "../components/ui/MarkdownViewRenderer";
import { smartPasteVisiblePreview } from "./smartPastePresentation";
import type { SmartPasteAttachment } from "../stores/chatHistoryStore";

const attachment: SmartPasteAttachment = {
  id: "summary-test",
  filename: "console-log.txt",
  mode: "summary",
  text: "SOURCE SENTENCE NEVER TO BE MISTAKEN FOR SUMMARY",
  characterCount: 47,
  summary: "GENERATED SUMMARY: GPU completed 30030 tokens.",
  createdAt: 1,
};

describe("Smart Paste summary presentation", () => {
  test("summary attachment cards preview generated output rather than the original paste", () => {
    expect(smartPasteVisiblePreview(attachment)).toBe(attachment.summary);
    expect(smartPasteVisiblePreview({ ...attachment, mode: "context" })).toBe(attachment.text);
  });

  test("expanded preview opens on the complete summary with the original still accessible", () => {
    const html = renderToStaticMarkup(<SmartPasteTextPreview attachment={attachment} />);
    expect(html).toContain("Generated summary");
    expect(html).toContain("GENERATED SUMMARY: GPU completed 30030 tokens.");
    expect(html).toContain("View original pasted text");
    expect(html).toContain(attachment.text);
    expect(html.indexOf("GENERATED SUMMARY")).toBeLessThan(html.indexOf(attachment.text));
  });

  test("generated summary uses the Markdown viewer and renders headings and emphasis", () => {
    const markdown = "## Findings\n\n**GPU** completed `30030` tokens.";
    const html = renderToStaticMarkup(<SmartPasteTextPreview attachment={{ ...attachment, summary: markdown }} />);
    expect(html).toContain('data-smart-paste-generated-summary');
    expect(html).not.toContain('<pre data-smart-paste-generated-summary');
    expect(html).toContain("View original pasted text");
    const renderedMarkdown = renderToStaticMarkup(<MarkdownViewRenderer markdown={markdown} />);
    expect(renderedMarkdown).toContain("<h2");
    expect(renderedMarkdown).toContain('data-streamdown="strong"');
    expect(renderedMarkdown).toContain("<code");
  });
});
