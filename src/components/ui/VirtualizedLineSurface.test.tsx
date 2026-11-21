import { describe, expect, test } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { VirtualizedLineSurface } from "./VirtualizedLineSurface";

describe("citation line coordinates", () => {
  test("a bounded external-file slice displays and highlights the original line numbers", () => {
    const html = renderToStaticMarkup(
      <VirtualizedLineSurface
        lines={[[{ text: "first cited line" }], [{ text: "second cited line" }]]}
        wrap
        focusLine={7903}
        lineNumberOffset={7901}
      />,
    );
    expect(html).toContain("7902");
    expect(html).toContain("7903");
    expect(html).toContain("bg-[rgba(var(--mode-accent-rgb),0.18)]");
    expect(html).not.toContain(">1</span>");
  });
});
