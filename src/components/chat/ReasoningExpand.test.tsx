import { describe, expect, test } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { readFileSync } from "node:fs";
import { ChatTimelineBubble, type ChatTimelineBubblePart } from "./ChatTimelineBubble";
import { centerStageHeading, openReasoningCenterStage, useCenterStageStore } from "../../stores/centerStageStore";
import { COMPOSER_MAX_VISIBLE_LINES } from "./composer/ChatComposerEditor";

const reasoningParts: ChatTimelineBubblePart[] = [
  { kind: "reasoning", id: "r1", content: "line one\nline two" },
];

describe("reasoning expand control", () => {
  test("the expand button renders only when a handler is supplied", () => {
    const withHandler = renderToStaticMarkup(
      createElement(ChatTimelineBubble, {
        parts: reasoningParts,
        streaming: false,
        onExpandReasoning: () => {},
      }),
    );
    expect(withHandler).toContain("data-chat-reasoning-expand");
    expect(withHandler).toContain('aria-label="Expand reasoning"');

    // ChatTimelineBubble stays store-free: a caller that wires nothing renders
    // no control rather than reaching for the center-stage store itself.
    const withoutHandler = renderToStaticMarkup(
      createElement(ChatTimelineBubble, { parts: reasoningParts, streaming: false }),
    );
    expect(withoutHandler).not.toContain("data-chat-reasoning-expand");
  });

  test("the collapse toggle survives being split out of the header button", () => {
    // The expand control forced the header from a single full-width button into
    // a row. Nested buttons are invalid, so the toggle had to keep its own.
    const markup = renderToStaticMarkup(
      createElement(ChatTimelineBubble, {
        parts: reasoningParts,
        streaming: false,
        onExpandReasoning: () => {},
      }),
    );
    expect(markup).toContain("data-chat-reasoning-toggle");
    expect(markup).toContain('aria-expanded="false"');
  });

  test("expanding opens reasoning as read-only text on the center stage", () => {
    useCenterStageStore.getState().closeCenterStage();
    openReasoningCenterStage("thought stream");

    const payload = useCenterStageStore.getState().payload;
    expect(payload).toEqual({ kind: "text", title: "Reasoning", content: "thought stream" });
    // Reasoning has no file behind it, so the heading comes from `title`.
    expect(payload && centerStageHeading(payload)).toBe("Reasoning");

    useCenterStageStore.getState().closeCenterStage();
    expect(useCenterStageStore.getState().payload).toBeNull();
  });
});

describe("composer height cap", () => {
  test("the composer stops growing at ten lines and scrolls", () => {
    expect(COMPOSER_MAX_VISIBLE_LINES).toBe(10);

    // The regression was an unbounded editor pushing the send controls off
    // screen, so both halves of the fix have to be present: a ceiling, and a
    // scroller once the ceiling is reached.
    const source = readFileSync("src/components/chat/composer/ChatComposerEditor.tsx", "utf8");
    expect(source).toContain("maxHeight: COMPOSER_MAX_HEIGHT");
    expect(source).toContain("overflow-y-auto");
    // The ceiling must be in `em` so it is ten *rendered* line boxes. Deriving
    // it from the --font-body token measured 8.75 lines in the running app,
    // because the token is 14px while the editor resolves to 16px.
    const ceiling = source
      .split("\n")
      .find((line) => line.includes("const COMPOSER_MAX_HEIGHT"));
    expect(ceiling).toContain("em`");
    expect(ceiling).not.toContain("var(--font-body)");
  });
});
