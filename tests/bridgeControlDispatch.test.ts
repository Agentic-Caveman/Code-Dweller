import { describe, expect, test } from "bun:test";
import { classifyBridgeDispatch, createBridgeDispatcher } from "../src/lib/bridgeControlDispatch";

describe("bridge control dispatch", () => {
  test("the live ingress uses the control dispatcher before model idle waits", async () => {
    const source = await Bun.file("src/lib/bridgeChatRouter.ts").text();
    expect(source).toContain("createBridgeDispatcher<MessagingAgentInboundPayload>");
    expect(source).toContain("if (!control && !(await waitForIdleChat(routed.store)))");
  });
  test("stop and steering bypass an unresolved model turn", async () => {
    let release!: () => void;
    const held = new Promise<void>((resolve) => { release = resolve; });
    const calls: string[] = [];
    const dispatch = createBridgeDispatcher<string>(() => "chat", classifyBridgeDispatch, async (text, control) => {
      calls.push(text);
      if (!control) await held;
    }, (error) => { throw error; });
    const turn = dispatch("work");
    await Promise.resolve();
    await dispatch("/interrupt");
    await dispatch("/steer check the tests");
    expect(calls).toEqual(["work", "/interrupt", "/steer check the tests"]);
    release();
    await turn;
  });
  test("skills cannot bypass serialization and independent chats do not block", async () => {
    expect(classifyBridgeDispatch("/skill test")).toBe("conversation");
    expect(classifyBridgeDispatch("hello /interrupt")).toBe("conversation");
    const calls: string[] = [];
    let release!: () => void;
    const held = new Promise<void>((resolve) => { release = resolve; });
    const dispatch = createBridgeDispatcher<{ chat: string; text: string }>(p => p.chat, () => "conversation", async p => {
      calls.push(p.text);
      if (p.text === "a1") await held;
    }, (error) => { throw error; });
    const first = dispatch({ chat: "a", text: "a1" });
    const second = dispatch({ chat: "a", text: "a2" });
    await dispatch({ chat: "b", text: "b1" });
    expect(calls).toEqual(["a1", "b1"]);
    release(); await Promise.all([first, second]);
    expect(calls).toEqual(["a1", "b1", "a2"]);
  });
});
