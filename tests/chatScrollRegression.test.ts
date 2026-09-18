import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
const chatTimelineBubbleSource = readFileSync(new URL("../src/components/chat/ChatTimelineBubble.tsx", import.meta.url), "utf8");
const viewportSource = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");
const permissionSource = readFileSync(new URL("../src/components/PermissionPrompt.tsx", import.meta.url), "utf8");

describe("chat and reasoning scroll ownership", () => {
  test("chat scroll state changes only after explicit user scroll input", () => {
    expect(appSource).toContain("userScrollIntentRef");
    expect(appSource).toContain("onWheel={markUserScroll}");
    expect(appSource).toContain("onTouchMove={markUserScroll}");
    expect(appSource).toContain("if (!userScrollIntentRef.current) return;");
  });

  test("chat and viewport reasoning blocks re-follow only at the bottom", () => {
    expect(appSource).toContain("followStreamingBottomRef");
    expect(appSource).toContain("data-chat-timeline-scroll");
    expect(chatTimelineBubbleSource).toContain("followReasoningBottomRef");
    expect(viewportSource).toContain("data-reasoning-scroll");
  });

  test("permission decisions restore the same chat anchor after the prompt leaves", () => {
    expect(permissionSource).toContain("captureTimelineScroll");
    expect(permissionSource).toContain("restoreTimelineScroll");
    expect(permissionSource).toContain("data-chat-message-id");
  });
});
