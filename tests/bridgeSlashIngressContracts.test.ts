import { describe, expect, test } from "bun:test";

describe("messaging bridge slash ingress", () => {
  test("Rust admits authorized slash text to the renderer command router", async () => {
    const source = await Bun.file("src-tauri/src/messaging.rs").text();
    expect(source).toContain("let slash_command = body.starts_with('/');");
    expect(source).toContain("MESSAGING_AGENT_INBOUND_EVENT");
    expect(source).not.toContain("Slash commands are not accepted through messaging bridges.");
  });

  test("slash commands skip the temporary model-processing acknowledgement", async () => {
    const source = await Bun.file("src-tauri/src/messaging.rs").text();
    expect(source).toContain("if !slash_command {");
  });
});
