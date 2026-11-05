import { afterAll, describe, expect, test } from "bun:test";
import { attachToPage, CdpError, defaultPick, waitForEndpoint } from "../scripts/lib/cdp.mjs";

// The CDP client under `scripts/lib` is what keeps the manual harnesses off a
// browser-owning dependency, so it is the risky part of that arrangement and
// gets tested against a fake endpoint rather than a real renderer.
//
// A fake is enough: what can break here is framing, the id/response
// correlation, event delivery, exception surfacing, and the target picker —
// none of which need a browser to exercise.

function startFakeCdpServer(options: { failList?: boolean; throwOnEvaluate?: boolean } = {}) {
  const sockets = new Set<WebSocket>();
  const received: any[] = [];

  const server = Bun.serve({
    port: 0,
    async fetch(request) {
      const url = new URL(request.url);
      if (url.pathname === "/json/list") {
        if (options.failList) return new Response("no", { status: 500 });
        // The WebSocket URL has to be real: the client connects to it, and a
        // placeholder would test nothing past the target picker.
        const base = `ws://127.0.0.1:${server.port}/ws`;
        return Response.json([
          { type: "page", url: "devtools://devtools/bundled/x", webSocketDebuggerUrl: base },
          { type: "page", url: "http://127.0.0.1:1420/", webSocketDebuggerUrl: base },
        ]);
      }
      if (url.pathname === "/ws") {
        if (server.upgrade(request)) return undefined as unknown as Response;
        return new Response("upgrade failed", { status: 400 });
      }
      return new Response("not found", { status: 404 });
    },
    websocket: {
      // A harness thinks in tens of seconds; the default idle timeout is
      // shorter than some of its waits.
      idleTimeout: 60,
      open(socket) {
        sockets.add(socket);
      },
      close(socket) {
        sockets.delete(socket);
      },
      message(socket, raw) {
        const message = JSON.parse(String(raw));
        received.push(message);
        const reply = (result: unknown) => socket.send(JSON.stringify({ id: message.id, result }));
        if (message.method === "Runtime.evaluate") {
          if (options.throwOnEvaluate) {
            socket.send(
              JSON.stringify({
                id: message.id,
                error: { code: -32000, message: "boom" },
              }),
            );
            return;
          }
          // A tiny model of a page: enough for the client's Boolean() probe
          // to mean something, and a resolved value to prove awaitPromise.
          const expression: string = message.params.expression;
          // `readyState` before `false`: the client's own probe wrapper always
          // contains a `catch { return false }`, so a naive substring match on
          // "false" would answer every wait with false.
          const value = expression.includes("slow")
            ? 42
            : expression.includes("document.readyState")
              ? "complete"
              : expression.includes("Boolean(false)")
                ? false
                : "evaluated";
          reply({ result: { value } });
          if (expression.includes("notify")) {
            socket.send(JSON.stringify({ method: "Page.loadEventFired", params: { timestamp: 1 } }));
          }
          return;
        }
        if (message.method === "Page.loadEventFired") {
          // A real event is a frame with no `id`. A request that only ever
          // emits one would leave the client's pending entry unresolved for as
          // long as the socket lives, so the notification that triggers the
          // event in this fake is `Runtime.evaluate`, which is answered too.
          reply({});
          socket.send(JSON.stringify({ method: "Page.loadEventFired", params: { timestamp: 1 } }));
          return;
        }
        reply({});
      },
    },
  });

  return {
    endpoint: `http://127.0.0.1:${server.port}`,
    received,
    close: () => {
      for (const socket of sockets) socket.close();
      server.stop(true);
    },
  };
}

const servers: Array<ReturnType<typeof startFakeCdpServer>> = [];
function fake(options?: Parameters<typeof startFakeCdpServer>[0]) {
  const server = startFakeCdpServer(options);
  servers.push(server);
  return server;
}
afterAll(() => {
  for (const server of servers) server.close();
});

describe("the CDP client", () => {
  test("picks the app page and skips devtools pages", async () => {
    const server = fake();
    const page = await attachToPage(server.endpoint);
    expect(await page.evaluate("document.title")).toBe("evaluated");
    await page.close();
  });

  test("picks a narrowed target when the caller asks for one", async () => {
    const server = fake();
    const page = await attachToPage(server.endpoint, (pages) =>
      pages.find((entry: any) => entry.url === "http://127.0.0.1:1420/"),
    );
    expect(await page.evaluate("1")).toBe("evaluated");
    await page.close();
  });

  test("correlates concurrent calls by id", async () => {
    const server = fake();
    const page = await attachToPage(server.endpoint);
    const results = await Promise.all([
      page.evaluate("a"),
      page.evaluate("b"),
      page.evaluate("slow"),
    ]);
    expect(results).toEqual(["evaluated", "evaluated", 42]);
    const ids = server.received.map((message: any) => message.id);
    expect(new Set(ids).size).toBe(ids.length);
    await page.close();
  });

  test("passes awaitPromise so an async page function resolves", async () => {
    const server = fake();
    const page = await attachToPage(server.endpoint);
    await page.evaluate("(async () => 1)()");
    const call = server.received.find((message: any) => message.method === "Runtime.evaluate");
    expect(call.params.awaitPromise).toBe(true);
    expect(call.params.returnByValue).toBe(true);
    await page.close();
  });

  test("surfaces a protocol error instead of hanging", async () => {
    const server = fake({ throwOnEvaluate: true });
    const page = await attachToPage(server.endpoint);
    await expect(page.evaluate("1")).rejects.toThrow(CdpError);
    await page.close();
  });

  test("delivers events to a waiter and to a listener", async () => {
    const server = fake();
    const page = await attachToPage(server.endpoint);
    const seen: unknown[] = [];
    const off = page.on("Page.loadEventFired", (params) => seen.push(params));
    const waiting = page.once("Page.loadEventFired");
    await page.evaluate("notify");
    await waiting;
    await Bun.sleep(50);
    expect(seen.length).toBe(1);
    off();
    await page.close();
  });

  test("waitFor resolves once the expression is truthy", async () => {
    const server = fake();
    const page = await attachToPage(server.endpoint);
    await page.waitFor("document.readyState");
    await page.close();
  });

  test("waitFor gives up rather than spinning forever", async () => {
    const server = fake();
    const page = await attachToPage(server.endpoint);
    // Matched on the message rather than the class: the client is an .mjs
    // module and the test is TypeScript, and a cross-realm `instanceof` would
    // be testing the module system rather than the timeout.
    await expect(
      page.waitFor("false", { timeoutMs: 300, label: "false" }),
    ).rejects.toThrow("timed out waiting for false");
    await page.close();
  });

  test("an endpoint that is not up fails with an explanation", async () => {
    await expect(attachToPage("http://127.0.0.1:1")).rejects.toThrow(/is not answering/);
  });

  test("an endpoint that answers 500 fails with the remedy", async () => {
    const server = fake({ failList: true });
    await expect(attachToPage(server.endpoint)).rejects.toThrow(/CD_DEBUG_URL/);
  });

  test("waitForEndpoint gives up rather than spinning forever", async () => {
    const server = fake({ failList: true });
    await expect(waitForEndpoint(server.endpoint, { timeoutMs: 400 })).rejects.toThrow(CdpError);
  });

  test("the default picker ignores devtools and keeps real pages", () => {
    expect(
      defaultPick([
        { type: "page", url: "devtools://devtools/bundled/x" },
        { type: "page", url: "http://127.0.0.1:1420/" },
      ])?.url,
    ).toBe("http://127.0.0.1:1420/");
  });
});
