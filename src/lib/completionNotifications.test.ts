import { afterEach, describe, expect, test } from "bun:test";
import {
  notifyCompletion,
  resetCompletionNotificationState,
} from "./completionNotifications";

afterEach(() => resetCompletionNotificationState());

describe("completion notifications", () => {
  test("notifies once per completion and carries owner routing data", async () => {
    const sent: unknown[] = [];
    const adapter = {
      isPermissionGranted: async () => true,
      send: (options: unknown) => sent.push(options),
    };
    const record = {
      attentionId: "completion-a",
      sessionId: "session-a",
      title: "Work completed",
      bodyPreview: "finished",
    };

    expect(await notifyCompletion(record, adapter)).toBe(true);
    expect(await notifyCompletion(record, adapter)).toBe(false);
    expect(sent).toEqual([
      expect.objectContaining({
        extra: { completionId: "completion-a", sessionId: "session-a" },
      }),
    ]);
  });

  test("does not send when permission is unavailable", async () => {
    let calls = 0;
    const adapter = {
      isPermissionGranted: async () => false,
      send: () => { calls += 1; },
    };
    expect(await notifyCompletion({
      attentionId: "completion-b",
      sessionId: "session-b",
      title: "Work completed",
      bodyPreview: "finished",
    }, adapter)).toBe(false);
    expect(calls).toBe(0);
  });
});
