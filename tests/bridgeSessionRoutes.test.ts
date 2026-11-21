import { describe, expect, test } from "bun:test";
import { bridgeConversationKey } from "../src/lib/bridgeSessionRoutes";

describe("bridge conversation identity", () => {
  test("senders, destinations and providers stay separate even with delimiters in IDs", () => {
    const first = bridgeConversationKey({ bridge: "telegram", chatId: "a:b", senderId: "c" });
    expect(first).not.toBe(bridgeConversationKey({ bridge: "telegram", chatId: "a", senderId: "b:c" }));
    expect(first).not.toBe(bridgeConversationKey({ bridge: "discord", chatId: "a:b", senderId: "c" }));
    expect(first).not.toBe(bridgeConversationKey({ bridge: "telegram", chatId: "a:b", senderId: "other" }));
  });
});
