import { describe, expect, test } from "bun:test";

describe("messaging bridge slash ingress", () => {
  test("Rust admits authorized slash text to the renderer command router", async () => {
    const source = await Bun.file("src-tauri/src/messaging.rs").text();
    expect(source).toContain("let slash_command = body.starts_with('/');");
    expect(source).toContain("MESSAGING_AGENT_INBOUND_EVENT");
    expect(source).not.toContain("Slash commands are not accepted through messaging bridges.");
  });

  test("ordinary chat reaches the agent without sending a separate queue notice", async () => {
    const source = await Bun.file("src-tauri/src/messaging.rs").text();
    expect(source.includes('format!("accepted:{receipt}")')).toBe(false);
  });

  test("bridge text delivery sends the message without an internal session header", async () => {
    const source = await Bun.file("src-tauri/src/messaging_delivery.rs").text();
    expect(source.includes("&delivery.text, &delivery.key).is_ok()")).toBe(true);
  });
});
