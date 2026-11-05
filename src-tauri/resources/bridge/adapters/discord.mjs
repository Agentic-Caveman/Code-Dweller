// Discord adapter — discord.js over the authenticated Gateway WebSocket.
// Message Content is a privileged intent that must be toggled in the
// Developer Portal; a disallowed-intents login failure is surfaced with a
// targeted error because it is the #1 real-world failure mode.
// v1 scope: DMs only (the Channel partial is required or DMs never fire).

import fs from "node:fs";
import path from "node:path";
import os from "node:os";

export function createDiscordAdapter(ctx) {
  let client = null;
  let state = "disconnected";
  let account = null;

  async function loadDeps() {
    try {
      return await import("discord.js");
    } catch (error) {
      const err = new Error(
        `Discord dependencies missing (${error.message}). Run "npm install" in the bridge sidecar directory.`,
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
      if (!token) throw new Error("Discord bot token is required");
      const { Client, GatewayIntentBits, Partials, Events } = await loadDeps();
      if (client) {
        try { await client.destroy(); } catch { /* already destroyed */ }
        client = null;
      }
      const candidate = new Client({
        intents: [
          GatewayIntentBits.Guilds,
          GatewayIntentBits.GuildMessages,
          GatewayIntentBits.DirectMessages,
          GatewayIntentBits.MessageContent,
        ],
        partials: [Partials.Channel],
      });
      candidate.on(Events.MessageCreate, async (message) => {
        if (message.author.bot) return;
        if (message.guildId) return; // DMs only in v1
        let voiceNotePath;
        let attachmentKind = null;
        for (const attachment of message.attachments.values()) {
          const type = attachment.contentType ?? "";
          if (type.startsWith("audio/ogg") || attachment.name?.endsWith(".ogg")) {
            try {
              const dir = path.join(os.tmpdir(), "codedweller-bridge");
              fs.mkdirSync(dir, { recursive: true });
              voiceNotePath = path.join(dir, `dc-voice-${Date.now()}.ogg`);
              const download = await fetch(attachment.url);
              fs.writeFileSync(voiceNotePath, Buffer.from(await download.arrayBuffer()));
            } catch {
              voiceNotePath = undefined;
            }
          } else if (type.startsWith("image/")) {
            attachmentKind = "image";
          } else {
            attachmentKind = "file";
          }
        }
        if (!message.content && !voiceNotePath && !attachmentKind) return;
        ctx.emitInbound({
          bridge: "discord",
          providerMessageId: message.id,
          senderId: message.author.id,
          senderDisplay: message.author.tag ?? message.author.username,
          chatId: message.channelId,
          text: message.content || undefined,
          voiceNotePath,
          attachmentKind,
          timestamp: new Date().toISOString(),
        });
      });
      candidate.on(Events.Error, (error) => {
        ctx.emitStatus("discord", "error", { detail: String(error?.message ?? error) });
      });

      const ready = new Promise((resolve, reject) => {
        candidate.once(Events.ClientReady, resolve);
        candidate.once(Events.Invalidated, () => reject(new Error("Discord session invalidated")));
        setTimeout(() => reject(new Error("Discord login timed out")), 30_000);
      });
      try {
        await candidate.login(token);
        await ready;
      } catch (error) {
        try { await candidate.destroy(); } catch { /* best effort */ }
        const text = String(error?.message ?? error);
        if (/disallowed.?intents/i.test(text)) {
          const err = new Error(
            "Discord refused the connection: enable Message Content Intent for this bot in the Developer Portal (Bot → Privileged Gateway Intents).",
          );
          err.bridgeCode = "missing-intent";
          throw err;
        }
        if (/token/i.test(text)) {
          const err = new Error(`Discord rejected this token (${text}).`);
          err.bridgeCode = "bad-token";
          throw err;
        }
        throw error;
      }
      client = candidate;
      state = "connected";
      account = `discord:${candidate.user.tag}`;
      ctx.emitStatus("discord", "connected", { account });
      return { account };
    },
    async stop() {
      if (client) {
        try { await client.destroy(); } catch { /* already destroyed */ }
        client = null;
      }
      state = "disconnected";
      account = null;
      return {};
    },
    async logout() {
      return this.stop();
    },
    async send(body) {
      if (!client || state !== "connected") throw new Error("Discord bridge is not connected");
      const chatId = body.chatId;
      if (!chatId) throw new Error("chatId is required");
      const channel = await client.channels.fetch(chatId);
      if (!channel?.isSendable?.() && !channel?.send) throw new Error("Discord channel is not sendable");
      if (body.voiceNotePath) {
        await channel.send({ files: [{ attachment: body.voiceNotePath, name: "voice-note.ogg" }] });
      } else {
        await channel.send(String(body.text ?? ""));
      }
      return {};
    },
  };
}
