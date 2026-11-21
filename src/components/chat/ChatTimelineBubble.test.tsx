import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { ChatTimelineBubble } from "./ChatTimelineBubble";

describe("ChatTimelineBubble streaming visibility", () => {
  it("uses the cursor without a redundant streaming message", () => {
    const html = renderToStaticMarkup(
      <ChatTimelineBubble parts={[]} interactionMode="caveman" streaming />,
    );
    expect(html).not.toContain("Working on your response");
    expect(html).toContain('data-chat-stream-cursor');
  });

  it("shows normal streamed prose instead of the pending placeholder", () => {
    const html = renderToStaticMarkup(
      <ChatTimelineBubble
        parts={[{ kind: "markdown", id: "content", content: "Making a historical map." }]}
        interactionMode="caveman"
        streaming
      />,
    );
    expect(html).toContain("Making a historical map.");
    expect(html).not.toContain("Working on your response");
  });

  it("does not show pending status when a turn is finished", () => {
    const html = renderToStaticMarkup(
      <ChatTimelineBubble parts={[]} interactionMode="caveman" streaming={false} />,
    );
    expect(html).not.toContain('data-chat-stream-cursor');
  });
});
