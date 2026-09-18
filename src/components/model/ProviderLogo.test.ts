import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { ProviderLogo } from "./ProviderLogo";

describe("ProviderLogo", () => {
  test("uses a known provider asset and preserves an accessible label", () => {
    const html = renderToStaticMarkup(createElement(ProviderLogo, { logoKey: "openai", providerLabel: "OpenAI", size: "sm" }));
    expect(html).toContain("data-provider-logo=\"openai\"");
    expect(html).toContain("aria-label=\"OpenAI\"");
  });

  test("falls back to provider initials without the generic CPU glyph", () => {
    const html = renderToStaticMarkup(createElement(ProviderLogo, { logoKey: "unknown", providerLabel: "Unknown Provider", size: "icon" }));
    expect(html).toContain("UP");
    expect(html).not.toContain("lucide-cpu");
  });
});
