import { describe, expect, test } from "bun:test";
import { splitText, sendTextParts } from "../src-tauri/resources/bridge/message-parts.mjs";

describe("complete bridge review delivery", () => {
  test("Unicode content is preserved in ordered parts below the limit", () => {
    const text = "😀plan\n".repeat(1500);
    const parts = splitText(text, 2000);
    expect(parts.length).toBeGreaterThan(1);
    expect(parts.every((part: string) => part.length <= 2000)).toBe(true);
    expect(parts.map((part: string) => part.replace(/^\[\d+\/\d+\]\n/, "")).join("")).toBe(text);
    expect(parts.every((part: string) => !/[\uD800-\uDBFF]$/.test(part))).toBe(true);
  });
  test("a partial retry resumes acknowledged parts without repeating them", async () => {
    const messages: string[] = [];
    let failed = false;
    const adapter = { send: async (body: { text: string }) => {
      if (messages.length === 1 && !failed) { failed = true; throw new Error("disconnected"); }
      messages.push(body.text); return { providerMessageIds: [String(messages.length)] };
    } };
    const body = { chatId: "123", text: "x".repeat(5000), deliveryId: "delivery-1" };
    await expect(sendTextParts(adapter, "discord", body)).rejects.toThrow("disconnected");
    const result = await sendTextParts(adapter, "discord", body);
    expect(messages.length).toBe(3);
    expect(result.partCount).toBe(3);
    await sendTextParts(adapter, "discord", body);
    expect(messages.length).toBe(3);
    await expect(sendTextParts(adapter, "discord", { ...body, text: "different" })).rejects.toThrow();
  });
});
