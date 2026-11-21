import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { followChatBottomAfterLayout } from "../src/lib/chatScrollFollow";

const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
const chatTimelineBubbleSource = readFileSync(new URL("../src/components/chat/ChatTimelineBubble.tsx", import.meta.url), "utf8");
const permissionSource = readFileSync(new URL("../src/components/PermissionPrompt.tsx", import.meta.url), "utf8");

describe("chat and reasoning scroll ownership", () => {
  test("chat scroll state changes only after explicit user scroll input", () => {
    expect(appSource).toContain("userScrollIntentRef");
    expect(appSource).toContain("onWheel={markUserScroll}");
    expect(appSource).toContain("onTouchMove={markUserScroll}");
    expect(appSource).toContain("if (!userScrollIntentRef.current) return;");
  });

  test("chat owns streaming follow while reasoning opens in the center stage", () => {
    expect(appSource).toContain("followStreamingBottomRef");
    expect(appSource).toContain("data-chat-timeline-scroll");
    expect(chatTimelineBubbleSource).toContain("data-chat-reasoning-expand");
    expect(chatTimelineBubbleSource).not.toContain("followReasoningBottomRef");
    expect(appSource).toContain("onExpandReasoning={openReasoningCenterStage}");
  });

  test("permission decisions leave timeline scrolling to its owning chat surface", () => {
    expect(permissionSource).toContain("releaseFocus();");
    expect(permissionSource).toContain("await respondToPermission(");
    expect(permissionSource).not.toContain("restoreTimelineScroll");
    expect(permissionSource).not.toContain("timeline.scrollTop");
  });

  test("jump follow reaches the real bottom after an offscreen message expands", () => {
    let top = 0;
    const timeline = {
      scrollHeight: 1400,
      clientHeight: 500,
      get scrollTop() { return top; },
      set scrollTop(value: number) { top = Math.max(0, Math.min(value, this.scrollHeight - this.clientHeight)); },
    };
    const follow = { stickToBottom: true, pendingMessageAnchor: false, userScrollPending: false };
    expect(followChatBottomAfterLayout(timeline, follow)).toBe(true);
    expect(timeline.scrollTop).toBe(900);
    // content-visibility replaced placeholder sizes after the initial jump
    timeline.scrollHeight = 4000;
    expect(followChatBottomAfterLayout(timeline, follow)).toBe(true);
    expect(timeline.scrollTop).toBe(3500);
    expect(followChatBottomAfterLayout(timeline, follow)).toBe(false);
  });

  test("layout changes do not override a user reading or an active send anchor", () => {
    const timeline = { scrollHeight: 3000, clientHeight: 600, scrollTop: 500 };
    expect(followChatBottomAfterLayout(timeline, {
      stickToBottom: false, pendingMessageAnchor: false, userScrollPending: false,
    })).toBe(false);
    expect(followChatBottomAfterLayout(timeline, {
      stickToBottom: true, pendingMessageAnchor: true, userScrollPending: false,
    })).toBe(false);
    expect(followChatBottomAfterLayout(timeline, {
      stickToBottom: true, pendingMessageAnchor: false, userScrollPending: true,
    })).toBe(false);
    expect(timeline.scrollTop).toBe(500);
  });
});
