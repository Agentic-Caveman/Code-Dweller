// A small Chrome DevTools Protocol client, over Bun's native WebSocket.
//
// Why this exists: Code Dweller does not own a browser. `browser_*` drives the
// in-app WebView2 pane, and `debug_*` attaches to an explicitly supplied local
// CDP endpoint. The manual verification harnesses under `scripts/` therefore
// attach to a running app's WebView2 rather than launching a headless Chromium
// of their own — the architecture that replaced the owned browser in 39abb9bc.
//
// There is deliberately no npm dependency here. A CDP client is a WebSocket, a
// message counter, and a few method calls; pulling in Puppeteer to avoid
// writing 150 lines would put a browser-owning package back into the
// dependency graph, which is the thing this module is here to avoid.

/** Thrown when the endpoint says no, so a harness fails with a reason. */
export class CdpError extends Error {}

async function listTargets(httpEndpoint) {
  let response;
  try {
    response = await fetch(`${httpEndpoint.replace(/\/$/, "")}/json/list`);
  } catch (error) {
    // Nothing is listening, or the port is firewalled. A refused connection is
    // the most common way to run this, so it gets the same remedy as a bad
    // status rather than a bare "Unable to connect".
    throw new CdpError(
      `${httpEndpoint} is not answering (${error.message}). Start the app with ` +
        `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=<port>, or set ` +
        `CD_DEBUG_URL to an endpoint that is already up.`,
    );
  }
  if (!response.ok) {
    throw new CdpError(
      `${httpEndpoint} did not answer /json/list (${response.status}). Start the app with ` +
        `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=<port>, or set ` +
        `CD_DEBUG_URL to an endpoint that is already up.`,
    );
  }
  return response.json();
}

/** Wait for a debugger endpoint to answer, for harnesses that launch the app themselves. */
export async function waitForEndpoint(httpEndpoint, { timeoutMs = 60_000 } = {}) {
  const deadline = Date.now() + timeoutMs;
  let lastError;
  while (Date.now() < deadline) {
    try {
      return await listTargets(httpEndpoint);
    } catch (error) {
      lastError = error;
      await Bun.sleep(250);
    }
  }
  throw new CdpError(`no CDP endpoint at ${httpEndpoint}: ${lastError?.message ?? "timed out"}`);
}

/**
 * The page a harness wants: the app's own UI webview, not a devtools page and
 * not the browser pane. `pick` receives every target so a caller can narrow it.
 */
export async function attachToPage(httpEndpoint, pick = defaultPick) {
  const targets = await listTargets(httpEndpoint);
  const target = pick(targets.filter((entry) => entry.type === "page"));
  if (!target) {
    throw new CdpError(
      `no page target matched at ${httpEndpoint}. Saw: ` +
        targets.map((entry) => `${entry.type}:${entry.url}`).join(", "),
    );
  }
  return connectToTarget(target);
}

/** The app's UI, identified the way the F7 harnesses identify it. */
export function defaultPick(pages) {
  return pages.find((entry) => !entry.url.startsWith("devtools://")) ?? pages[0];
}

function connectToTarget(target) {
  const socket = new WebSocket(target.webSocketDebuggerUrl);
  const pending = new Map();
  const listeners = new Map();
  let nextId = 0;
  let closed = null;

  socket.addEventListener("message", (event) => {
    const message = JSON.parse(event.data);
    if (message.id !== undefined) {
      const entry = pending.get(message.id);
      if (!entry) return;
      pending.delete(message.id);
      if (message.error) {
        entry.reject(new CdpError(`${message.error.message} (${message.error.code})`));
      } else {
        entry.resolve(message.result);
      }
      return;
    }
    for (const handler of listeners.get(message.method) ?? []) {
      handler(message.params);
    }
  });

  socket.addEventListener("close", () => {
    closed = new CdpError(`the CDP connection to ${target.url} closed`);
    for (const entry of pending.values()) entry.reject(closed);
    pending.clear();
  });

  const ready = new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", () => reject(new CdpError(`could not open ${target.webSocketDebuggerUrl}`)), {
      once: true,
    });
  });

  function send(method, params = {}) {
    // The socket is still opening when the session is handed back, and sending
    // on a CONNECTING socket throws InvalidStateError. Every call waits for the
    // open rather than making the caller do it.
    return ready.then(() => {
      if (closed) return Promise.reject(closed);
      const id = ++nextId;
      return new Promise((resolve, reject) => {
        pending.set(id, { resolve, reject });
        socket.send(JSON.stringify({ id, method, params }));
      });
    });
  }

  function on(method, handler) {
    if (!listeners.has(method)) listeners.set(method, new Set());
    listeners.get(method).add(handler);
    return () => listeners.get(method)?.delete(handler);
  }

  /** Resolve on the first `predicate(params)`, or reject on timeout. */
  function once(method, predicate = () => true, timeoutMs = 30_000) {
    return new Promise((resolve, reject) => {
      const off = on(method, (params) => {
        if (!predicate(params)) return;
        off();
        clearTimeout(timer);
        resolve(params);
      });
      const timer = setTimeout(() => {
        off();
        reject(new CdpError(`timed out waiting for ${method}`));
      }, timeoutMs);
    });
  }

  /**
   * Evaluate in the page and return the value. `awaitPromise` is on, so an
   * async IIFE resolves before the value comes back — without it a harness
   * that awaits anything would read `undefined`.
   */
  async function evaluate(expression) {
    const result = await send("Runtime.evaluate", {
      expression,
      awaitPromise: true,
      returnByValue: true,
      userGesture: true,
    });
    if (result.exceptionDetails) {
      const description =
        result.exceptionDetails.exception?.description ?? result.exceptionDetails.text;
      throw new CdpError(`evaluate failed: ${description}`);
    }
    return result.result?.value;
  }

  /** Poll `expression` until it is truthy. */
  async function waitFor(expression, { timeoutMs = 30_000, intervalMs = 200, label = expression } = {}) {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      if (await evaluate(`(() => { try { return Boolean(${expression}); } catch { return false; } })()`)) {
        return;
      }
      if (Date.now() > deadline) {
        throw new CdpError(`timed out waiting for ${label}`);
      }
      await Bun.sleep(intervalMs);
    }
  }

  const sleep = (ms) => Bun.sleep(ms);

  return {
    send,
    on,
    once,
    evaluate,
    waitFor,
    sleep,
    close: async () => {
      try {
        socket.close();
      } catch {
        // Already gone; nothing to release.
      }
    },
  };
}
