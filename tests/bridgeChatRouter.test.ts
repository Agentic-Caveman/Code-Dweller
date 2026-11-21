import { afterEach, expect, test } from "bun:test";
import { initBridgeChatRouter } from "../src/lib/bridgeChatRouter";
import { createChatHistoryStore, findChatHistoryStore, registerChatHistoryStore, resetChatHistoryRegistryForTests } from "../src/stores/chatHistoryStore";
import { MESSAGING_AGENT_INBOUND_EVENT, type MessagingAgentInboundPayload } from "../src/ipc/messaging";

const runtime = globalThis as typeof globalThis & { window?: unknown; __TAURI_INTERNALS__?: unknown };
const previousWindow = runtime.window;
const previousInternals = runtime.__TAURI_INTERNALS__;
afterEach(() => {
  runtime.window = previousWindow;
  runtime.__TAURI_INTERNALS__ = previousInternals;
  resetChatHistoryRegistryForTests();
});

test("all three bridges run the tagged session and send its final answer to the admitted destination", async () => {
  const callbacks = new Map<number, (event: unknown) => void>();
  const listeners = new Map<string, (event: unknown) => void>();
  const replies: Array<Record<string, any>> = [];
  const turns: { bridge: string; content: string; source?: string; receipt?: string }[] = [];
  let rejected = 0;
  let stale = false;
  runtime.window = runtime;
  runtime.__TAURI_INTERNALS__ = {
    transformCallback: (callback: (event: unknown) => void) => { const id = callbacks.size + 1; callbacks.set(id, callback); return id; },
    invoke: async (command: string, args: Record<string, any>) => {
      if (command === "plugin:event|listen") { listeners.set(args.event, callbacks.get(args.handler)!); return 1; }
      if (command === "messaging_get_state") return { bridges: [], sessionBindings: [], conversationalVoiceReplies: false };
      if (command === "messaging_validate_ingress") {
        if (stale) throw new Error("The bridge tag moved.");
        return { sessionId: `session-${args.receipt}` };
      }
      if (command === "messaging_send_bridge_reply") { replies.push(args.request); return { sent: true }; }
      if (command === "messaging_report_ingress_error") { rejected++; return; }
      throw new Error(`Unexpected bridge command: ${command}`);
    },
  };
  for (const bridge of ["discord", "telegram", "whatsapp"] as const) {
    const store = createChatHistoryStore();
    registerChatHistoryStore(store, `session-${bridge}`);
    store.setState({ sessionId: `session-${bridge}`, messages: [{ id: "answer", role: "assistant", content: `${bridge} answer`, status: "ready" }],
      sendMessage: async (content, options) => {
        turns.push({ bridge, content, source: options?.bridgeSource, receipt: options?.bridgeIngressReceipt });
        return { kind: "streamed", assistantMessageId: "answer" } as never;
      },
    });
  }
  await initBridgeChatRouter();
  const emit = (bridge: "discord" | "telegram" | "whatsapp") => {
    const payload: MessagingAgentInboundPayload = { bridge, senderId: "123", senderDisplay: "Owner", chatId: `dm-${bridge}`,
      text: "Continue", isVoiceTranscript: false, timestamp: "2026-11-10T12:00:00Z", ingressReceipt: bridge, sessionId: `session-${bridge}` };
    listeners.get(MESSAGING_AGENT_INBOUND_EVENT)!({ payload });
  };
  for (const bridge of ["discord", "telegram", "whatsapp"] as const) {
    emit(bridge);
    for (let i = 0; i < 100 && !replies.some(reply => reply.bridge === bridge); i++) await new Promise(resolve => setTimeout(resolve, 1));
    expect(replies.find(reply => reply.bridge === bridge)).toMatchObject({ bridge, chatId: `dm-${bridge}`, text: `${bridge} answer`, ingressReceipt: bridge });
    expect(turns).toContainEqual({ bridge, content: "Continue", source: `${bridge === "whatsapp" ? "WhatsApp" : bridge === "telegram" ? "Telegram" : "Discord"} · Owner`, receipt: bridge });
  }
  stale = true;
  emit("discord");
  for (let i = 0; i < 100 && !rejected; i++) await new Promise(resolve => setTimeout(resolve, 1));
  expect(rejected).toBe(1);
  expect(turns).toHaveLength(3);
  expect(replies).toHaveLength(3);
  stale = false;
  findChatHistoryStore("session-discord")!.setState({ sendMessage: async () => ({
    kind: "noModel", noModelMessage: "Choose a model in the connected session.",
  }) as never });
  emit("discord");
  for (let i = 0; i < 100 && replies.length < 4; i++) await new Promise(resolve => setTimeout(resolve, 1));
  expect(replies[3].text).toBe("Choose a model in the connected session.");
});
