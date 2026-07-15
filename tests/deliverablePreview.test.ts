import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { DeliverableCard } from "../src/components/ArtifactsTab";
import {
  isHtmlDeliverable,
  parseDeliverables,
  type DeliverableArtifact,
} from "../src/lib/deliverableArtifacts";

function artifact(ext: string): DeliverableArtifact {
  return { path: `E:\\cave\\thing.${ext}`, filename: `thing.${ext}`, ext };
}

describe("isHtmlDeliverable", () => {
  test("html and htm qualify; other displayable text does not", () => {
    expect(isHtmlDeliverable(artifact("html"))).toBe(true);
    expect(isHtmlDeliverable(artifact("htm"))).toBe(true);
    for (const ext of ["md", "txt", "svg", "css", "js", "json", ""]) {
      expect(isHtmlDeliverable(artifact(ext))).toBe(false);
    }
  });

  test("parsed html deliverables stay html-previewable end to end", () => {
    const [parsed] = parseDeliverables(
      "Final Deliverable Location: E:\\code\\the_cave\\iphone-home-screen.html",
    );
    expect(parsed.ext).toBe("html");
    expect(isHtmlDeliverable(parsed)).toBe(true);
  });
});

describe("DeliverableCard preview affordances", () => {
  test("html deliverables get Preview and Browser buttons", () => {
    const markup = renderToStaticMarkup(
      createElement(DeliverableCard, { artifact: artifact("html") }),
    );
    expect(markup).toContain('data-testid="deliverable-preview-window"');
    expect(markup).toContain('data-testid="deliverable-open-browser"');
    expect(markup).toContain("Render in the sandboxed preview window");
    expect(markup).toContain("Open in your default browser");
  });

  test("non-html deliverables do not offer rendered preview", () => {
    for (const ext of ["md", "txt", "rs"]) {
      const markup = renderToStaticMarkup(
        createElement(DeliverableCard, { artifact: artifact(ext) }),
      );
      expect(markup).not.toContain('data-testid="deliverable-preview-window"');
      expect(markup).not.toContain('data-testid="deliverable-open-browser"');
    }
  });
});
