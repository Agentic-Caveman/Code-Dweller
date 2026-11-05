// Telegram adapter — Bot API over grammY long polling. Stateless HTTP loop:
// no inbound port, no webhook, correct for a desktop app. Token is validated
// with getMe before polling starts so a bad token fails the start request.

import fs from "node:fs";
import path from "node:path";
import os from "node:os";

export function createTelegramAdapter(ctx) {
  let bot = null;
  let state = "disconnected";
  let account = null;

  async function loadDeps() {
    try {
      return await import("grammy");
    } catch (error) {
      const err = new Error(
        `Telegram dependencies missing (${error.message}). Run "npm install" in the bridge sidecar directory.`,
      );
      err.bridgeCode = "deps-missing";
      throw err;
    }
  }

  return {
    snapshot() {
      return { state, account };
    },
    async start(body) {
      const token = String(body.token ?? "").trim();
      if (!token) throw new Error("Telegram bot token is required");
      const { Bot } = await loadDeps();
      if (bot) {
        try { await bot.stop(); } catch { /* not polling */ }
        bot = null;
      }
      const candidate = new Bot(token);
      let me;
      try {
        me = await candidate.api.getMe();
      } catch (error) {
        const err = new Error(`Telegram rejected this token (${error?.description ?? error?.message ?? error}).`);
        err.bridgeCode = "bad-token";
        throw err;
      }
      candidate.on("message", async (context) => {
        const message = context.message;
        if (!message || message.chat.type !== "private") return; // DMs only in v1
        let voiceNotePath;
        if (message.voice) {
          try {
            const file = await context.getFile();
            const url = `https://api.telegram.org/file/bot${token}/${file.file_path}`;
            const dir = path.join(os.tmpdir(), "codedweller-bridge");
            fs.mkdirSync(dir, { recursive: true });
            voiceNotePath = path.join(dir, `tg-voice-${Date.now()}.ogg`);
            const download = await fetch(url);
            fs.writeFileSync(voiceNotePath, Buffer.from(await download.arrayBuffer()));
          } catch {
            voiceNotePath = undefined;
          }
        }
        const attachmentKind = message.photo ? "image" : message.document ? "file" : null;
        if (!message.text && !voiceNotePath && !attachmentKind) return;
        ctx.emitInbound({
          bridge: "telegram",
          providerMessageId: String(message.message_id),
          senderId: String(message.from.id),
          senderDisplay: [message.from.first_name, message.from.last_name].filter(Boolean).join(" ") || message.from.username || String(message.from.id),
          chatId: String(message.chat.id),
          text: message.text ?? undefined,
          voiceNotePath,
          attachmentKind,
          timestamp: new Date().toISOString(),
        });
      });
      candidate.catch((error) => {
        ctx.emitStatus("telegram", "error", { detail: String(error?.message ?? error) });
      });
      bot = candidate;
      // bot.start() resolves only when polling stops; fire and monitor.
      bot.start({ drop_pending_updates: true }).catch((error) => {
        state = "disconnected";
        ctx.emitStatus("telegram", "disconnected", { detail: String(error?.message ?? error) });
      });
      state = "connected";
      account = `telegram:@${me.username}`;
      ctx.emitStatus("telegram", "connected", { account });
      return { account };
    },
    async stop() {
      if (bot) {
        try { await bot.stop(); } catch { /* not polling */ }
        bot = null;
      }
      state = "disconnected";
      account = null;
      return {};
    },
    async logout() {
      return this.stop();
    },
    async send(body) {
      if (!bot || state !== "connected") throw new Error("Telegram bridge is not connected");
      const chatId = body.chatId;
      if (!chatId) throw new Error("chatId is required");
      if (body.voiceNotePath) {
        const { InputFile } = await loadDeps();
        await bot.api.sendVoice(chatId, new InputFile(body.voiceNotePath));
      } else {
        await bot.api.sendMessage(chatId, String(body.text ?? ""));
      }
      return {};
    },
  };
}
