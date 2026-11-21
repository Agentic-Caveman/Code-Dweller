import { expect, test } from "bun:test";
import { bridgeSenderName } from "../src/lib/bridgeSenderNames";
import type { MessagingBridgeCard } from "../src/ipc/messaging";

function bridge(id: "whatsapp" | "telegram" | "discord", account: string, name?: string): MessagingBridgeCard {
  return { id, allowlist: [account], allowlistNames: name ? { [account]: name } : {} } as MessagingBridgeCard;
}

test("names resolve through normalized platform account IDs", () => {
  const bridges = [bridge("whatsapp", "+14155552671", "Joe"), bridge("telegram", "telegram:123456789", "Jane"), bridge("discord", "987654321", "Casey")];
  expect(bridgeSenderName("WhatsApp", "14155552671", bridges)).toBe("Joe");
  expect(bridgeSenderName("Telegram", "123456789", bridges)).toBe("Jane");
  expect(bridgeSenderName("Discord", "987654321", bridges)).toBe("Casey");
});

test("missing labels and unrelated senders use personalization fallback", () => {
  const bridges = [bridge("whatsapp", "+14155552671"), bridge("telegram", "123", "Jane")];
  expect(bridgeSenderName("WhatsApp", "14155552671", bridges)).toBeNull();
  expect(bridgeSenderName("Telegram", "456", bridges)).toBeNull();
  expect(bridgeSenderName("Discord", "123", bridges)).toBeNull();
});

test("editing a name changes the resolved label without changing the sender ID", () => {
  const saved = bridge("telegram", "123", "Jane");
  expect(bridgeSenderName("Telegram", "123", [saved])).toBe("Jane");
  expect(bridgeSenderName("Telegram", "123", [{ ...saved, allowlistNames: { "123": "Janet" } }])).toBe("Janet");
});
