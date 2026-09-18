// Run against the browser dev sandbox: bun scripts/verify-workspace-resize.mjs [url]
// Measures the real grid handler without accessing the desktop session files.
import assert from "node:assert/strict";
import puppeteer from "puppeteer";

const browser = await puppeteer.launch({ headless: true });
try {
  const page = await browser.newPage();
  await page.setViewport({ width: 1600, height: 1000 });
  let catalogRequests = 0;
  page.on("request", (request) => {
    if (request.url().includes("/__codedweller/session-list")) catalogRequests++;
  });
  await page.goto(process.argv[2] ?? "http://127.0.0.1:1420/", { waitUntil: "networkidle0" });
  await page.waitForSelector("[data-session-workspace]");
  await page.evaluate(async () => {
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
  });
  await page.waitForSelector("[data-workspace-divider]");
  await new Promise((resolve) => setTimeout(resolve, 600));
  const divider = await page.$("[data-workspace-divider]");
  const box = await divider.boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  catalogRequests = 0;
  await page.evaluate(() => { window.resizeMeasurements.commits = 0; window.resizeMeasurements.writes = 0; });
  await page.mouse.down();
  await page.mouse.move(box.x - 300, box.y + box.height / 2, { steps: 60 });
  const duringDrag = await page.evaluate(() => ({ ...window.resizeMeasurements }));
  await page.mouse.up();
  await new Promise((resolve) => setTimeout(resolve, 500));
  const afterRelease = await page.evaluate(() => window.resizeMeasurements);
  const finalBox = await divider.boundingBox();
  assert.ok(Math.abs(finalBox.x - box.x) > 200, "the divider must actually move");
  assert.equal(catalogRequests, 0, "resizing must not re-read the session catalog");
  console.log(JSON.stringify({ catalogRequests, duringDrag, afterRelease }, null, 2));
  console.log("Workspace resize: divider moved without session catalog requests.");
} finally {
  await browser.close();
}
