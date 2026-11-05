import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { userMessageDisplay } from "../src/lib/chatMessageDisplay";

const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
const chatTimelineBubbleSource = readFileSync(new URL("../src/components/chat/ChatTimelineBubble.tsx", import.meta.url), "utf8");
const appCss = readFileSync(new URL("../src/App.css", import.meta.url), "utf8");

describe("Electron-parity streaming visuals", () => {
  test("renders Streamdown streaming markdown with Shiki code plugin", () => {
    expect(chatTimelineBubbleSource).toContain("<ChatMessageMarkdown");
    expect(chatTimelineBubbleSource).toContain("content={part.content}");
    expect(chatTimelineBubbleSource).toContain("streaming={streaming}");

    expect(appCss).toContain('@source "../node_modules/streamdown/dist/*.js";');
    expect(appCss).toContain('@source "../node_modules/@streamdown/code/dist/*.js";');
  });
});


describe("Electron-parity scroll and user messages", () => {
  test("collapses user messages after 300 characters and expands to full content", () => {
    const content = `${"a".repeat(300)}tail`;

    expect(userMessageDisplay(content, false)).toEqual({
      text: "a".repeat(300),
      collapsible: true,
      collapsed: true,
    });
    expect(userMessageDisplay(content, true)).toEqual({
      text: content,
      collapsible: true,
      collapsed: false,
    });
    expect(userMessageDisplay("short", false)).toEqual({
      text: "short",
      collapsible: false,
      collapsed: false,
    });
  });

  test("uses the Electron top fade, landing offset, and full-content edit path", () => {
    expect(appSource).toContain('className="chat-timeline-scroll h-full');
    expect(appCss).toContain(".chat-timeline-scroll");
    // Top fade tightened to a slim 32px edge (was 80px) so the user message lands
    // higher and stays fully opaque; landing offset lowered to match (was 96px).
    expect(appCss).toContain("transparent 0%, black 32px");
    expect(appSource).toContain("nodeRect.top - elRect.top - 48");
    expect(appSource).toContain("userMessageDisplay(message.content, userMessageExpanded)");
    expect(appSource).toContain('data-chat-user-message-toggle="true"');
    expect(appSource).toContain('userMessageExpanded ? "Show less" : "Show more"');
    expect(appSource).toContain("const [draft, setDraft] = useState(message.content)");
    expect(appSource.match(/setDraft\(message\.content\)/g)?.length).toBeGreaterThanOrEqual(2);
  });
});
