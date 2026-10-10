import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { DeliverableCard } from "../src/components/ArtifactsTab";
import { CodeModeStoreProvider } from "../src/stores/codeModeContext";
import { createCodeModeStore } from "../src/stores/codeModeStore";
import {
  isHtmlDeliverable,
  parseDeliverables,
  pathIdentity,
  type DeliverableArtifact,
} from "../src/lib/deliverableArtifacts";

function artifact(ext: string): DeliverableArtifact {
  return { path: `E:\\cave\\thing.${ext}`, filename: `thing.${ext}`, ext };
}

function renderCard(deliverable: DeliverableArtifact): string {
  return renderToStaticMarkup(
    createElement(
      CodeModeStoreProvider,
      { store: createCodeModeStore(null) },
      createElement(DeliverableCard, { artifact: deliverable }),
    ),
  );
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

describe("absolute Windows paths, written either way", () => {
  test("a forward-slash drive path is a path, not prose", () => {
    const [parsed] = parseDeliverables("I created the handoff markdown: E:/project/report.md");
    expect(parsed?.path).toBe("E:/project/report.md");
    expect(parsed?.filename).toBe("report.md");
    expect(parsed?.ext).toBe("md");
  });

  test("both spellings of the same file are one deliverable", () => {
    const parsed = parseDeliverables(
      "Wrote E:\\project\\report.md — see E:/Project/Report.md for the details.",
    );
    expect(parsed).toHaveLength(1);
  });

  test("identity folds separators and drive-letter case, and leaves POSIX alone", () => {
    expect(pathIdentity("E:\\project\\report.md")).toBe(pathIdentity("E:/Project/Report.md"));
    expect(pathIdentity("/home/ghost/a.md")).toBe("/home/ghost/a.md");
    expect(pathIdentity("/home/Ghost/a.md")).not.toBe("/home/ghost/a.md");
  });
});

describe("DeliverableCard preview affordances", () => {
  test("html deliverables get Preview and Browser buttons", () => {
    const markup = renderCard(artifact("html"));
    expect(markup).toContain('data-testid="deliverable-preview-window"');
    expect(markup).toContain('data-testid="deliverable-open-browser"');
    expect(markup).toContain("Render in the sandboxed preview window");
    expect(markup).toContain("Open in your default browser");
  });

  test("html opens in the internal Browser in every presentation; the system browser is Code's escape hatch", () => {
    for (const presentation of ["simple", "workflow", "full"] as const) {
      const markup = renderToStaticMarkup(
        createElement(
          CodeModeStoreProvider,
          { store: createCodeModeStore(null) },
          createElement(DeliverableCard, { artifact: artifact("html"), presentation }),
        ),
      );
      expect(markup).toContain('data-testid="deliverable-open-internal-browser"');
      expect(markup).toContain("Open in Browser");
      expect(markup).toContain('data-testid="deliverable-open"');
      if (presentation === "full") expect(markup).toContain('data-testid="deliverable-open-browser"');
      else expect(markup).not.toContain('data-testid="deliverable-open-browser"');
      // Caveman reads the result, not its file type.
      if (presentation === "simple") expect(markup).not.toContain(">html<");
      else expect(markup).toContain(">html<");
    }
  });

  test("non-html deliverables do not offer rendered preview", () => {
    for (const ext of ["md", "txt", "rs"]) {
      const markup = renderCard(artifact(ext));
      expect(markup).not.toContain('data-testid="deliverable-preview-window"');
      expect(markup).not.toContain('data-testid="deliverable-open-browser"');
    }
  });
});
