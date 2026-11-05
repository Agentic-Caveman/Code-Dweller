import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { ComposerControlRow } from "./ComposerControlRow";

describe("ComposerControlRow", () => {
  test("keeps external controls outside the composer and collapses labels to icons", () => {
    const button = (label: string) => createElement("button", { type: "button" }, label);
    const html = renderToStaticMarkup(createElement(ComposerControlRow, {
      mode: "tight",
      permission: button("Permissions"),
      root: button("select root"),
      reasoning: button("Max"),
      model: button("OpenAI"),
      context: button("Context"),
      composer: createElement("textarea", { "aria-label": "Composer" }),
    }));
    expect(html).toContain("data-composer-control-row=\"tight\"");
    expect(html).toContain("data-composer-external-controls=\"true\"");
    expect(html).toContain("data-composer-control=\"model-control\"");
    expect(html).toContain("data-composer-control=\"reasoning-control\"");
  });
});
