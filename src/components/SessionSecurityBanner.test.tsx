import { describe, expect, test } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { SessionTaintNotice } from "./SessionSecurityBanner";

function renderNotice(reason: string | null, minimized = false, details = false): string {
  return renderToStaticMarkup(
    createElement(SessionTaintNotice, {
      reason,
      minimized,
      details,
      onMinimize: () => {},
      onRestore: () => {},
      onToggleDetails: () => {},
    }),
  );
}

describe("session secret notice is a UI-only, truthful indicator", () => {
  test("an approved detector match is described as possible, not a confirmed exposure", () => {
    const markup = renderNotice("tier3-plaintext-grant", false, true);
    expect(markup).toContain("Possible sensitive text approved for sharing");
    expect(markup).toContain("may have been a false positive");
    expect(markup).toContain("not proof that a real secret was exposed");
    expect(markup).toContain("Backend protections remain strict");
    expect(markup).not.toContain("Plaintext Secret Exposed");
    expect(markup).toContain('data-taint-notice-minimize="true"');
  });

  test("minimizing keeps a small clickable security notice instead of removing all indication", () => {
    const markup = renderNotice("tier3-plaintext-grant", true);
    expect(markup).toContain('data-taint-notice-minimized="true"');
    expect(markup).toContain("Security notice");
    expect(markup).toContain("Show session notice");
    expect(markup).not.toContain("Context Tainted");
  });

  test("untrusted taint state is not presented as a harmless detector false positive", () => {
    const markup = renderNotice(null, true, true);
    expect(markup).toContain("Session security state needs attention");
    expect(markup).toContain("cannot verify this session");
    expect(markup).not.toContain('data-taint-notice-minimize="true"');
    expect(markup).not.toContain('data-taint-notice-minimized="true"');
  });
});
