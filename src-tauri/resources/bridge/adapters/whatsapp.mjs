// WhatsApp adapter — Baileys over the WhatsApp Web WebSocket.
//
// Auth is the multi-file auth directory written by Baileys itself; no token.
// A missing session makes Baileys emit rotating QR strings which we forward
// raw (the UI renders them client-side). An existing session reconnects with
// no QR — that is the app-relaunch path.

import fs from "node:fs";
import path from "node:path";

export function createWhatsappAdapter(ctx) {
  let sock = null;
  let state = "disconnected";
  let account = null;
  let authDir = null;
  let stopping = false;

  async function loadDeps() {
    try {
      const baileys = await import("@whiskeysockets/baileys");
      const pino = (await import("pino")).default;
      return { baileys, pino };
    } catch (error) {
      const err = new Error(
        `WhatsApp dependencies missing (${error.message}). Run "npm install" in the bridge sidecar directory.`,
      );
      err.bridgeCode = "deps-missing";
      throw err;
    }
  }

  async function connect() {
    const { baileys, pino } = await loadDeps();
    const { default: makeWASocket, useMultiFileAuthState, fetchLatestBaileysVersion, DisconnectReason, downloadMediaMessage } = baileys;
    const { state: authState, saveCreds } = await useMultiFileAuthState(authDir);
    const { version } = await fetchLatestBaileysVersion().catch(() => ({ version: undefined }));
    const logger = pino({ level: "silent" });

    sock = makeWASocket({
      version,
      auth: authState,
      logger,
      printQRInTerminal: false,
      markOnlineOnConnect: false,
    });
    sock.ev.on("creds.update", saveCreds);
    sock.ev.on("connection.update", (update) => {
      if (update.qr) {
        state = "pairing";
        ctx.emitQr(update.qr);
        ctx.emitStatus("whatsapp", "pairing");
      }
      if (update.connection === "open") {
        state = "connected";
        const raw = sock.user?.id ?? "";
        account = `+${raw.split(":")[0].split("@")[0]}`;
        ctx.emitStatus("whatsapp", "connected", { account: `whatsapp:${account}` });
      }
      if (update.connection === "close") {
        const statusCode = update.lastDisconnect?.error?.output?.statusCode;
        if (stopping) {
          state = "disconnected";
          return;
        }
        if (statusCode === DisconnectReason.loggedOut) {
          state = "logged_out";
          ctx.emitStatus("whatsapp", "logged_out");
        } else {
          state = "reconnecting";
          ctx.emitStatus("whatsapp", "reconnecting");
          setTimeout(() => connect().catch((error) => {
            state = "disconnected";
            ctx.emitStatus("whatsapp", "disconnected", { detail: String(error?.message ?? error) });
          }), 2_000);
        }
      }
    });
    sock.ev.on("messages.upsert", async ({ messages, type }) => {
      if (type !== "notify") return;
      for (const message of messages) {
        if (message.key.fromMe) {
          console.log(`[whatsapp] inbound dropped (fromMe — sent from the linked account): ${message.key.remoteJid ?? "?"}`);
          continue;
        }
        const chatId = message.key.remoteJid ?? "";
        // DMs only in v1. Newer WhatsApp sessions deliver DMs under opaque
        // privacy JIDs (@lid) instead of phone JIDs (@s.whatsapp.net).
        if (!chatId.endsWith("@s.whatsapp.net") && !chatId.endsWith("@lid")) {
          console.log(`[whatsapp] inbound dropped (non-DM jid): ${chatId}`);
          continue;
        }
        // For @lid chats the phone number is not in the JID; Baileys carries
        // the real phone JID alongside in the key. Fall back to the lid value
        // (which won't match a phone-based allowlist) only if none is present.
        const phoneJid = chatId.endsWith("@lid")
          ? (message.key.senderPn ?? message.key.remoteJidAlt ?? message.key.participantPn ?? null)
          : chatId;
        if (chatId.endsWith("@lid") && !phoneJid) {
          console.log(`[whatsapp] inbound from ${chatId}: no phone JID in message key; allowlist match will likely fail`);
        }
        const senderId = (phoneJid ?? chatId).split("@")[0].split(":")[0];
        console.log(`[whatsapp] inbound DM from ${senderId} (chat ${chatId})`);
        const content = message.message ?? {};
        const text = content.conversation ?? content.extendedTextMessage?.text ?? null;
        let voiceNotePath = null;
        if (content.audioMessage) {
          try {
            const buffer = await downloadMediaMessage(message, "buffer", {});
            voiceNotePath = path.join(tmpDir(), `wa-voice-${Date.now()}.ogg`);
            fs.writeFileSync(voiceNotePath, buffer);
          } catch {
            voiceNotePath = null;
          }
        }
        const attachmentKind = content.imageMessage ? "image" : content.documentMessage ? "file" : null;
        if (!text && !voiceNotePath && !attachmentKind) {
          console.log(`[whatsapp] inbound dropped (no text/voice/attachment) from ${senderId}`);
          continue;
        }
        ctx.emitInbound({
          bridge: "whatsapp",
          providerMessageId: message.key.id,
          senderId,
          senderDisplay: message.pushName ?? senderId,
          chatId,
          text: text ?? undefined,
          voiceNotePath: voiceNotePath ?? undefined,
          attachmentKind,
          timestamp: new Date().toISOString(),
        });
      }
    });
  }

  function tmpDir() {
    const dir = path.join(authDir, "..", "inbound-media");
    fs.mkdirSync(dir, { recursive: true });
    return dir;
  }

  return {
    snapshot() {
      return { state, account };
    },
    async start(body) {
      if (!body.authDir) throw new Error("authDir is required for the WhatsApp bridge");
      if (sock && (state === "connected" || state === "pairing")) return { pending: state === "pairing", account };
      authDir = body.authDir;
      fs.mkdirSync(authDir, { recursive: true });
      stopping = false;
      await connect();
      return { pending: true };
    },
    async stop() {
      stopping = true;
      try {
        sock?.end?.(undefined);
      } catch { /* already closed */ }
      sock = null;
      state = "disconnected";
      return {};
    },
    async logout() {
      stopping = true;
      try {
        await sock?.logout?.();
      } catch { /* session may already be invalid */ }
      try {
        sock?.end?.(undefined);
      } catch { /* already closed */ }
      sock = null;
      state = "disconnected";
      return {};
    },
    async send(body) {
      if (!sock || state !== "connected") throw new Error("WhatsApp bridge is not connected");
      const chatId = body.chatId;
      if (!chatId) throw new Error("chatId is required");
      if (body.voiceNotePath) {
        await sock.sendMessage(chatId, {
          audio: fs.readFileSync(body.voiceNotePath),
          mimetype: "audio/ogg; codecs=opus",
          ptt: true,
        });
      } else {
        await sock.sendMessage(chatId, { text: String(body.text ?? "") });
      }
      return {};
    },
  };
}
