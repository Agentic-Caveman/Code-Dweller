// Puppeteer lifecycle/UI acceptance harness for primary-agent workflow
// coordination (T11). Drives the browser dev fixture (no Tauri runtime) and
// asserts the approved UI contract. Run: bun scripts/verify-workflow-coordination-ui.mjs
import { spawn } from "node:child_process";
import puppeteer from "puppeteer";

const PORT = 1424;
const URL = `http://127.0.0.1:${PORT}/`;
const failures = [];
let checks = 0;

function ok(name, condition, detail = "") {
  checks += 1;
  if (condition) {
    console.log(`  ok ${name}`);
  } else {
    failures.push(`${name}${detail ? ` — ${detail}` : ""}`);
    console.error(`  FAIL ${name}${detail ? ` — ${detail}` : ""}`);
  }
}

async function count(page, selector) {
  return page.$$eval(selector, (nodes) => nodes.length).catch(() => 0);
}

async function text(page, selector) {
  return page.$eval(selector, (node) => node.textContent ?? "").catch(() => "");
}

async function waitForFixture(page) {
  await page.waitForFunction(() => Boolean(globalThis.__workflowVerification), { timeout: 30_000 });
}

const server = spawn("bun", ["run", "dev", "--", "--host", "127.0.0.1", "--port", String(PORT), "--strictPort"], {
  stdio: ["ignore", "pipe", "pipe"],
  shell: process.platform === "win32",
});
server.stdout.on("data", () => {});
server.stderr.on("data", () => {});

async function waitForServer() {
  for (let attempt = 0; attempt < 120; attempt += 1) {
    try {
      const response = await fetch(URL);
      if (response.ok) return;
    } catch {
      // not up yet
    }
    await new Promise((resolve) => setTimeout(resolve, 500));
  }
  throw new Error("dev server did not start");
}

try {
  await waitForServer();
  const browser = await puppeteer.launch({ headless: true });
  const page = await browser.newPage();
  await page.setViewport({ width: 1500, height: 950 });
  // domcontentloaded: vite's HMR websocket keeps the network from ever idling.
  await page.goto(URL, { waitUntil: "domcontentloaded", timeout: 60_000 });
  await waitForFixture(page);

  // 1. Internal repair events surface as neutral status, never chat prose.
  await page.evaluate(() => {
    globalThis.__workflowVerification.applyCoordinatorEvent({
      type: "workflowCoordinatorUpdated",
      workflowId: "fixture-workflow",
      sequence: 2,
      state: "repairing_narrow",
      round: 1,
    });
  });
  ok("repair status block renders", (await count(page, '[data-workflow-status="repairing_narrow"]')) === 1);
  ok(
    "status label is human-readable",
    (await text(page, "[data-workflow-status-label]")).includes("Repairing plan — round 1 of 3"),
  );
  const messagesAfterStatus = await page.evaluate(() => globalThis.__workflowVerification.assistantMessages());
  ok("internal status created no assistant message", messagesAfterStatus.length === 0);

  // 2. Stale coordinator sequences cannot regress the status.
  await page.evaluate(() => {
    globalThis.__workflowVerification.applyCoordinatorEvent({
      type: "workflowCoordinatorUpdated",
      workflowId: "fixture-workflow",
      sequence: 5,
      state: "awaiting_plan_review",
      round: 0,
    });
    globalThis.__workflowVerification.applyCoordinatorEvent({
      type: "workflowCoordinatorUpdated",
      workflowId: "fixture-workflow",
      sequence: 3,
      state: "repairing_narrow",
      round: 1,
    });
  });
  ok("stale status rejected", (await count(page, '[data-workflow-status="awaiting_plan_review"]')) === 1);

  // 3. Exactly-once visible message delivery with inline workflow artifact.
  const insertions = await page.evaluate(() => {
    const message = {
      messageId: "fixture-message-1",
      workflowId: "fixture-workflow",
      sessionId: "fixture-session",
      turnId: "fixture-turn",
      content: "Prepared 5 tasks across 2 phases. Review the plan before execution.",
      artifact: { kind: "workflow_plan", workflowId: "fixture-workflow", revisionId: "fixture-revision", status: "draft", phaseCount: 2, taskCount: 5 },
      createdAt: "2026-07-19T12:00:00Z",
    };
    const first = globalThis.__workflowVerification.deliverVisibleMessage(message);
    const second = globalThis.__workflowVerification.deliverVisibleMessage(message);
    return { first, second, messages: globalThis.__workflowVerification.assistantMessages() };
  });
  ok("first delivery inserts", insertions.first === true);
  ok("replayed delivery is idempotent", insertions.second === false);
  ok(
    "assistant transcript contains exactly the fake primary-agent output",
    insertions.messages.length === 1 &&
      insertions.messages[0] === "Prepared 5 tasks across 2 phases. Review the plan before execution.",
  );
  ok("inline workflow artifact renders in chat", (await count(page, '[data-chat-artifact="workflow_plan"]')) === 1);

  // 4. The floating Review Plan launcher is gone.
  ok("no floating plan launcher", (await count(page, "[data-plan-dag-launcher]")) === 0);

  // 5. Live task activity row with stable ordinals on the Task Board card.
  await page.evaluate(() => {
    globalThis.__workflowVerification.setTasks([
      {
        id: "fixture-task-10",
        taskId: "fixture-task-10",
        description: "Implement the tenth reviewed task",
        status: "active",
        created: "2026-07-19T10:00:00.000Z",
        source: "fixture",
        priority: "",
        stateHistory: [],
      },
    ]);
    globalThis.__workflowVerification.openTaskBoardPanel();
    globalThis.__workflowVerification.applyActivityEvent({
      type: "activityStarted",
      taskId: "fixture-task-10",
      activity: {
        id: "fixture-activity-1",
        workflowId: "fixture-workflow",
        revisionId: "fixture-revision",
        taskId: "fixture-task-10",
        attemptId: "attempt-1",
        agentTurnId: "turn-1",
        eventId: "fixture-activity-1",
        kind: "inference",
        status: "working",
        sequence: 2,
        planTaskOrdinal: 10,
        planTaskCount: 11,
        createdAt: "2026-07-19T10:00:01Z",
        updatedAt: "2026-07-19T10:00:02Z",
        summary: null,
        progress: ["Editing files"],
        reviewArtifact: null,
        evidence: null,
      },
    });
  });
  await page.waitForSelector('[data-task-id="fixture-task-10"] [data-task-live-activity]', { timeout: 15_000 });
  const liveText = await text(page, '[data-task-id="fixture-task-10"] [data-task-live-activity]');
  ok("live row uses the stable ordinal", liveText.includes("Task 10 inference · working"), liveText);
  ok(
    "exactly one live activity row on the card",
    (await page.$$eval('[data-task-id="fixture-task-10"] [data-task-live-activity]', (nodes) => nodes.length)) === 1,
  );
  ok("opaque task id is not the visible position", !liveText.includes("fixture-task-10"));

  // 6. Inference viewer streams read-only with no composer.
  await page.click('[data-task-id="fixture-task-10"] [data-task-live-activity]');
  await page.waitForSelector("[data-task-activity-viewer]", { timeout: 10_000 });
  ok("viewer opens", (await count(page, "[data-task-activity-viewer]")) === 1);
  ok("viewer has no composer", (await count(page, "[data-task-activity-viewer] textarea, [data-task-activity-viewer] input")) === 0);
  ok("model-authored progress streams", (await text(page, "[data-activity-progress-update]")).includes("Editing files"));
  await page.keyboard.press("Escape");
  await page.click('[data-task-activity-viewer] button[aria-label="Close activity viewer"]').catch(() => {});

  // 7. Advancing to review moves inference into history and swaps the live row.
  await page.evaluate(() => {
    globalThis.__workflowVerification.applyActivityEvent({
      type: "activityUpdated",
      taskId: "fixture-task-10",
      activity: {
        id: "fixture-activity-1",
        workflowId: "fixture-workflow",
        revisionId: "fixture-revision",
        taskId: "fixture-task-10",
        attemptId: "attempt-1",
        agentTurnId: "turn-1",
        eventId: "fixture-activity-1",
        kind: "inference",
        status: "finished",
        sequence: 3,
        planTaskOrdinal: 10,
        planTaskCount: 11,
        createdAt: "2026-07-19T10:00:01Z",
        updatedAt: "2026-07-19T10:00:03Z",
        summary: "Implemented the change with passing checks.",
        progress: ["Editing files"],
        reviewArtifact: null,
        evidence: null,
      },
    });
    globalThis.__workflowVerification.applyActivityEvent({
      type: "activityStarted",
      taskId: "fixture-task-10",
      activity: {
        id: "fixture-activity-2",
        workflowId: "fixture-workflow",
        revisionId: "fixture-revision",
        taskId: "fixture-task-10",
        attemptId: "attempt-1",
        agentTurnId: "turn-2",
        eventId: "fixture-activity-2",
        kind: "review",
        status: "started",
        sequence: 4,
        planTaskOrdinal: 10,
        planTaskCount: 11,
        createdAt: "2026-07-19T10:00:04Z",
        updatedAt: "2026-07-19T10:00:04Z",
        summary: null,
        progress: [],
        reviewArtifact: {
          implementationSummary: "The change lands cleanly.",
          changedFiles: ["src/lib.rs"],
          testsAndResults: ["cargo test — passed"],
          logicVerdict: "PASS",
          intentVerdict: "PASS",
          findings: [],
          correctiveWork: [],
          commitIdentities: ["abc1234"],
          approval: "approved",
        },
        evidence: null,
      },
    });
  });
  await page.waitForFunction(
    () => document.querySelector('[data-task-id="fixture-task-10"] [data-task-live-activity]')?.textContent?.includes("Task 10 review · started"),
    { timeout: 10_000 },
  );
  ok("live row advanced to review", true);

  // 8. Review modal defaults to plain language with expected sections.
  await page.click('[data-task-id="fixture-task-10"] [data-task-live-activity]');
  await page.waitForSelector("[data-task-review-modal]", { timeout: 10_000 });
  for (const section of ["Implementation summary", "Tests and results", "Logic and Intent"]) {
    ok(`review section "${section}"`, (await count(page, `[data-review-section="${section}"]`)) === 1);
  }
  ok("review approval status visible", (await count(page, '[data-review-approval="approved"]')) === 1);
  const diagnosticsOpen = await page.$eval("[data-review-diagnostics]", (node) => node.open).catch(() => true);
  ok("raw JSON hidden behind diagnostics", diagnosticsOpen === false);
  await page.click('[data-task-review-modal] button[aria-label="Close review"]');

  // 9. Silent refresh: the loading skeleton never re-activates after first load.
  const flashed = await page.evaluate(() => {
    globalThis.__workflowVerification.silentRefreshSimulation(3);
    return globalThis.__workflowVerification.boardLoading();
  });
  ok("no loading flash on silent refresh", flashed === false);
  ok("no 'loading tasks' text visible", !(await page.evaluate(() => document.body.innerText.toLowerCase().includes("loading tasks"))));

  // 10. Routine worker activity text never became an assistant message.
  const finalMessages = await page.evaluate(() => globalThis.__workflowVerification.assistantMessages());
  ok(
    "no worker lifecycle prose in chat",
    finalMessages.every((content) => !content.includes("Editing files") && !content.includes("review · started")),
  );

  await browser.close();
} catch (error) {
  failures.push(String(error));
  console.error(error);
} finally {
  server.kill();
}

console.log(`\n${checks - failures.length}/${checks} checks passed`);
if (failures.length > 0) {
  console.error(`FAILURES:\n- ${failures.join("\n- ")}`);
  process.exit(1);
}
console.log("workflow coordination UI verification passed");
