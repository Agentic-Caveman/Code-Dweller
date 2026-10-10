// Manual verification: dragging the workspace divider must move it, commit and
// persist the layout, and never re-read the session catalog.
//
// The property has no unit coverage. `workspaceLayoutStore.test.ts` covers
// layout *geometry* — placement, ratio clamping, sanitization — but nothing
// covers the coupling this is about: a resize commit that fans out into a
// catalog fetch is a real regression, and it is only visible with a real
// divider, a real drag, and a request counter.
//
//     bun run dev
//     # in another shell, the app with a debugger port:
//     set WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9222
//     bun scripts/verify-workspace-resize.mjs
//
// It attaches to the app's own WebView2 over CDP. It does not launch a browser:
// Code Dweller drives an in-app WebView2 pane and never owned a headless
// Chromium (deleted in 39abb9bc).
import assert from "node:assert/strict";
import { attachToPage } from "./lib/cdp.mjs";

const endpoint = process.env.CD_DEBUG_URL ?? "http://127.0.0.1:9222";
const appUrl = process.env.CD_APP_URL ?? "http://localhost:1420/";
const page = await attachToPage(endpoint);
try {
  let catalogRequests = 0;
  page.on("Network.requestWillBeSent", (params) => {
    if (params.request?.url?.includes("/__codedweller/session-list")) catalogRequests++;
  });
  await page.send("Network.enable");
  await page.send("Page.enable");
  // Always begin from the configured Tauri dev URL. A previous verification
  // may have navigated the shared WebView2 elsewhere, and attaching to that
  // stale target would turn a harness-ordering accident into a false failure.
  await page.send("Page.navigate", { url: appUrl });
  await page.waitFor("document.readyState === 'complete'", { label: "the Code Dweller document" });

  await page.evaluate(`(() => {
    const host = window.__TAURI_INTERNALS__;
    if (!host || typeof host.invoke !== "function") {
      return { ok: false, reason: "not the Tauri webview" };
    }
    return { ok: true };
  })()`).then((probe) => {
    assert.ok(probe.ok, `${probe.reason}: start the app, not a plain browser page`);
  });

  await page.waitFor("document.querySelector('[data-session-workspace]')", {
    label: "a session workspace",
  });
  await page.evaluate(`(async () => {
    const { useWorkspaceLayoutStore, WORKSTATION_LAYOUT_ID } = await import("/src/stores/workspaceLayoutStore.ts");
    useWorkspaceLayoutStore.getState().openSurface(WORKSTATION_LAYOUT_ID, {
      id: "resize-test:projectRoot", kind: "projectRoot", title: "Project Root",
      // Intentionally unresolved: this must still avoid catalog retries on
      // resize, independently of the resolver's known-owner fast path.
      ownerSessionId: "resize-test-missing-owner",
    });
    window.resizeMeasurements = { commits: 0, writes: 0 };
    useWorkspaceLayoutStore.subscribe(() => window.resizeMeasurements.commits++);
    const original = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      if (key.startsWith("codedweller.workspace.layout")) window.resizeMeasurements.writes++;
      return original.call(this, key, value);
    };
  })()`);

  await page.waitFor("document.querySelector('[data-workspace-divider]')", {
    label: "the workspace divider",
  });
  await page.sleep(600);

  const box = await page.evaluate(`(() => {
    const divider = document.querySelector("[data-workspace-divider]");
    const rect = divider.getBoundingClientRect();
    return { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
  })()`);

  const mouse = (type, x, y, extra = {}) =>
    page.send("Input.dispatchMouseEvent", {
      type,
      x,
      y,
      button: "left",
      buttons: type === "mouseReleased" ? 0 : 1,
      clickCount: 1,
      ...extra,
    });

  await mouse("mouseMoved", box.x + box.width / 2, box.y + box.height / 2);
  catalogRequests = 0;
  await page.evaluate("window.resizeMeasurements = { commits: 0, writes: 0 }");
  await mouse("mousePressed", box.x + box.width / 2, box.y + box.height / 2);
  const steps = 60;
  for (let step = 1; step <= steps; step += 1) {
    await mouse("mouseMoved", box.x + box.width / 2 - (300 * step) / steps, box.y + box.height / 2);
  }
  const duringDrag = await page.evaluate("({ ...window.resizeMeasurements })");
  await mouse("mouseReleased", box.x + box.width / 2 - 300, box.y + box.height / 2);
  await page.sleep(500);
  const afterRelease = await page.evaluate("window.resizeMeasurements");
  const finalBox = await page.evaluate(`(() => {
    const rect = document.querySelector("[data-workspace-divider]").getBoundingClientRect();
    return { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
  })()`);

  assert.ok(
    Math.abs(finalBox.x - box.x) > 200,
    `the divider must actually move (${box.x} -> ${finalBox.x})`,
  );
  assert.equal(catalogRequests, 0, "resizing must not re-read the session catalog");
  console.log(JSON.stringify({ catalogRequests, duringDrag, afterRelease }, null, 2));
  console.log("Workspace resize: divider moved without session catalog requests.");
} finally {
  await page.close();
}
