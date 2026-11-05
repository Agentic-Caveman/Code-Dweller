// Code Dweller messaging bridge sidecar.
//
// One long-lived Code Dweller gateway owns every platform connection.
// Platform adapters normalize
// messages to one envelope; all policy (allowlist, pairing, agent routing)
// stays in the Rust orchestrator — this process does platform I/O only.
//
// Transport: HTTP commands on 127.0.0.1:<BRIDGE_PORT> (Rust → Node) plus one
// long-lived SSE stream at GET /events (Node → Rust). Every request must
// carry the per-launch shared secret from BRIDGE_SECRET in x-bridge-secret.

import http from "node:http";
import { sendTextParts } from "./message-parts.mjs";
import { createWhatsappAdapter } from "./adapters/whatsapp.mjs";
import { createTelegramAdapter } from "./adapters/telegram.mjs";
import { createDiscordAdapter } from "./adapters/discord.mjs";

const PORT = Number(process.env.BRIDGE_PORT ?? 0);
const SECRET = process.env.BRIDGE_SECRET ?? "";
if (!PORT || !SECRET) {
  console.error("BRIDGE_PORT and BRIDGE_SECRET are required");
  process.exit(2);
}

/** @type {Set<import("node:http").ServerResponse>} */
const eventClients = new Set();

function emitEvent(event) {
  const frame = `data: ${JSON.stringify(event)}\n\n`;
  for (const client of eventClients) {
    try {
      client.write(frame);
    } catch {
      eventClients.delete(client);
    }
  }
}

const adapterContext = {
  emitStatus(bridge, status, extra = {}) {
    emitEvent({ type: "bridge.status", bridge, status, ...extra });
  },
  emitQr(qr) {
    emitEvent({ type: "whatsapp.qr", qr });
  },
  emitInbound(envelope) {
    emitEvent({ type: "message.inbound", envelope });
  },
};

const adapters = {
  whatsapp: createWhatsappAdapter(adapterContext),
  telegram: createTelegramAdapter(adapterContext),
  discord: createDiscordAdapter(adapterContext),
};

function readBody(request) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    request.on("data", (chunk) => chunks.push(chunk));
    request.on("end", () => {
      const raw = Buffer.concat(chunks).toString("utf-8");
      if (!raw) return resolve({});
      try {
        resolve(JSON.parse(raw));
      } catch (error) {
        reject(new Error(`invalid JSON body: ${error.message}`));
      }
    });
    request.on("error", reject);
  });
}

function sendJson(response, status, body) {
  const payload = JSON.stringify(body);
  response.writeHead(status, {
    "content-type": "application/json",
    "content-length": Buffer.byteLength(payload),
  });
  response.end(payload);
}

const server = http.createServer(async (request, response) => {
  if ((request.headers["x-bridge-secret"] ?? "") !== SECRET) {
    return sendJson(response, 401, { ok: false, error: "bad bridge secret" });
  }
  const url = new URL(request.url, "http://127.0.0.1");

  if (request.method === "GET" && url.pathname === "/health") {
    const bridges = {};
    for (const [id, adapter] of Object.entries(adapters)) {
      bridges[id] = adapter.snapshot();
    }
    return sendJson(response, 200, { ok: true, pid: process.pid, bridges });
  }

  if (request.method === "GET" && url.pathname === "/events") {
    response.writeHead(200, {
      "content-type": "text/event-stream",
      "cache-control": "no-cache",
      connection: "keep-alive",
    });
    response.write(": connected\n\n");
    eventClients.add(response);
    const keepalive = setInterval(() => {
      try {
        response.write(": keepalive\n\n");
      } catch {
        /* removed below on close */
      }
    }, 15_000);
    request.on("close", () => {
      clearInterval(keepalive);
      eventClients.delete(response);
    });
    return;
  }

  const match = url.pathname.match(/^\/bridges\/(whatsapp|telegram|discord)\/(start|stop|logout|send)$/);
  if (request.method === "POST" && match) {
    const adapter = adapters[match[1]];
    try {
      const body = await readBody(request);
      const result = match[2] === "send" ? await sendTextParts(adapter, match[1], body ?? {}) : await adapter[match[2]](body ?? {});
      return sendJson(response, 200, { ok: true, ...(result ?? {}) });
    } catch (error) {
      return sendJson(response, 200, {
        ok: false,
        error: String(error?.message ?? error),
        code: error?.bridgeCode ?? null,
      });
    }
  }

  sendJson(response, 404, { ok: false, error: "not found" });
});

server.listen(PORT, "127.0.0.1", () => {
  console.log(`bridge sidecar listening on 127.0.0.1:${PORT}`);
});

process.on("SIGTERM", () => process.exit(0));
process.on("SIGINT", () => process.exit(0));
