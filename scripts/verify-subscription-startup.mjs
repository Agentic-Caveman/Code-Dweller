// Run against the browser dev sandbox: bun scripts/verify-subscription-startup.mjs [url]
import assert from "node:assert/strict";
import puppeteer from "puppeteer";

const browser = await puppeteer.launch({ headless: true });
try {
  const page = await browser.newPage();
  await page.setViewport({ width: 1500, height: 950 });
  const pending = [];
  await page.setRequestInterception(true);
  page.on("request", (request) => {
    if (/\/__codedweller\/subscription-(status|models)/.test(request.url())) {
      pending.push(request); // Deliberately never answer until after selection.
    } else {
      void request.continue();
    }
  });
  await page.evaluateOnNewDocument(() => {
    // Exercise an existing installation's older cache with no connection flag.
    localStorage.setItem("cd_subscription_models", JSON.stringify({ chatgpt: [
      { id: "gpt-5.6-luna", label: "Luna", context_window: 128000 },
    ] }));
    localStorage.setItem("cd_model_favorites", JSON.stringify(["subscription:chatgpt:gpt-5.6-luna"]));
  });
  await page.goto(process.argv[2] ?? "http://127.0.0.1:1420/", { waitUntil: "domcontentloaded" });
  await page.waitForSelector('[data-model-picker="true"]', { timeout: 30000 });
  await page.click('[data-model-picker="true"]');
  const row = '[data-model-picker-row="subscription:chatgpt:gpt-5.6-luna"] [role="menuitemradio"]';
  await page.waitForSelector(row);
  await page.click(row);
  await page.waitForFunction(() => [...document.querySelectorAll("button")]
    .some((button) => button.textContent?.includes("Reserved for spawned sub-agent work.")));
  assert.ok(pending.length > 0, "subscription refreshes must still be pending");
  const state = await page.evaluate(async () => {
    const { useSubscriptionStore } = await import("/src/stores/subscriptionStore.ts");
    return { status: useSubscriptionStore.getState().statusHydrated, models: useSubscriptionStore.getState().modelsHydrated };
  });
  assert.deepEqual(state, { status: false, models: false });
  console.log("Luna opened role selection while status and model refreshes were still unanswered.");

  // Complete the role path as well. The injected IPC error uses the actual
  // Tauri {code, message} shape that the picker previously discarded.
  await page.evaluate(async () => {
    const { mockIPC } = await import("/node_modules/@tauri-apps/api/mocks.js");
    const active = {
      modelId: "gpt-5.6-luna", providerId: "chatgpt", route: "subscription", loaded: false,
      contextUsed: 0, contextMax: 128000, cumulativeInferredTokens: 0, frontierCostUsd: 0,
      modelRole: "both",
    };
    window.activationTest = { calls: [], finish: null };
    mockIPC(async (command, args) => {
      if (command === "inference_activate_subscription_model") {
        window.activationTest.calls.push(args);
        await new Promise((resolve, reject) => {
          window.activationTest.finish = (succeed) => succeed ? resolve() : reject({
            code: "SUBSCRIPTION_FAILED", message: "Test catalog request timed out.",
          });
        });
        active.loaded = true;
        return { ...active };
      }
      if (command === "inference_get_status") return { ...active };
      throw new Error(`No test response for ${command}`);
    }, { shouldMockEvents: true });
  });
  const clickBoth = () => page.evaluate(() => [...document.querySelectorAll("button")]
    .find((button) => button.textContent?.includes("Main chat + sub-agents share this model."))?.click());
  await clickBoth();
  await page.waitForFunction(() => window.activationTest.calls.length === 1);
  await page.evaluate(() => window.activationTest.finish(false));
  await page.waitForFunction(() => document.body.textContent?.includes("Test catalog request timed out."));
  assert.ok(!(await page.evaluate(() => document.body.textContent)).includes("Failed to select model."));
  await clickBoth();
  await page.waitForFunction(() => window.activationTest.calls.length === 2);
  await page.evaluate(() => window.activationTest.finish(true));
  await page.waitForFunction(() => document.querySelector('[data-model-picker="true"]')?.getAttribute("aria-expanded") === "false");
  const calls = await page.evaluate(() => window.activationTest.calls);
  assert.ok(calls.every((call) => call.modelId === "gpt-5.6-luna" && call.providerId === "chatgpt" && call.role === "both"));
  const loaded = await page.evaluate(async () => {
    const { useActiveModelStore } = await import("/src/stores/activeModelStore.ts");
    return Object.values(useActiveModelStore.getState().bySession).some((status) =>
      status?.loaded && status.modelId === "gpt-5.6-luna" && status.modelRole === "both");
  });
  assert.ok(loaded, "successful activation must update the active model store");
  console.log("Both activation: structured error displayed; successful retry updated the active model and closed the picker (mock IPC).");
} finally {
  await browser.close();
}
