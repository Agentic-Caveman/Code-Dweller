import { spawn } from "node:child_process";
import puppeteer from "puppeteer";

const PORT = 1429;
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
    } catch {}
    await new Promise((resolve) => setTimeout(resolve, 500));
  }
  throw new Error("dev server did not start");
}

try {
  await waitForServer();
  const browser = await puppeteer.launch({ headless: true });
  const page = await browser.newPage();

  // Basic mounting & legacy stack reference check across 1600px, 1000px, 700px viewports
  for (const width of [1600, 1000, 700]) {
    await page.setViewport({ width, height: 900 });
    await page.goto(URL, { waitUntil: "domcontentloaded", timeout: 60_000 });
    await page.waitForSelector('[data-chat-composer="true"]', { timeout: 15_000 });

    ok(`composer mounted at ${width}px`, true);

    const isMirrorPresent = await page.evaluate(() =>
      Boolean(document.querySelector("[data-composer-slash-mirror]")),
    );
    ok(`legacy slash mirror absent at ${width}px`, !isMirrorPresent);

    const isTextareaPresent = await page.evaluate(() =>
      Boolean(document.querySelector("textarea[data-chat-composer]")),
    );
    ok(`legacy textarea absent at ${width}px`, !isTextareaPresent);
  }

  // 1. Multiline Line Break Verification (line1\nline2)
  await page.setViewport({ width: 1600, height: 900 });
  await page.goto(URL, { waitUntil: "domcontentloaded", timeout: 60_000 });
  await page.waitForSelector('[data-chat-composer="true"]', { timeout: 15_000 });

  await page.evaluate(() => {
    window.__workflowVerification?.clearComposer?.();
  });
  await new Promise((resolve) => setTimeout(resolve, 300));

  await page.click('[data-chat-composer="true"]');
  await page.keyboard.type("line1");
  await page.keyboard.down("Shift");
  await page.keyboard.press("Enter");
  await page.keyboard.up("Shift");
  await page.keyboard.type("line2");
  await new Promise((resolve) => setTimeout(resolve, 100));

  const multilineNormalizedText = await page.evaluate(() => {
    const composer = document.querySelector('[data-chat-composer="true"]');
    return composer ? (composer.innerText || composer.textContent || "").replace(/\r\n/g, "\n").trim() : "";
  });
  ok(
    "Shift+Enter in Lexical composer creates exact multiline line break (line1\\nline2)",
    multilineNormalizedText === "line1\nline2",
    `actual text: ${JSON.stringify(multilineNormalizedText)}`,
  );

  // 2. Streamdown Incomplete Code Fence Streaming Verification
  await page.evaluate(() => {
    window.__workflowVerification?.clearMessages?.();
    window.__workflowVerification?.injectTimelineMessage?.({
      id: "msg-streamdown-partial-test",
      role: "assistant",
      content: "```json\n{\n  \"status\": \"partial_stream\"\n",
      status: "streaming",
      createdAt: Date.now(),
    });
  });

  await page.waitForSelector('[data-chat-message-role="assistant"]', { timeout: 15_000 });

  const streamdownVerification = await page.evaluate(() => {
    const msgEl = document.querySelector('[data-chat-message-role="assistant"]');
    if (!msgEl) return { ok: false, reason: "assistant message container missing" };
    const preEl = msgEl.querySelector("pre");
    const codeEl = msgEl.querySelector("code");
    const contentText = msgEl.textContent || "";

    const hasCodeContainer = Boolean(preEl || codeEl);
    const containsPartialContent = contentText.includes("partial_stream");
    const outsideFenceLeakage = document.querySelectorAll("body > pre, body > code").length > 0;

    return {
      ok: hasCodeContainer && containsPartialContent && !outsideFenceLeakage,
      hasCodeContainer,
      containsPartialContent,
      outsideFenceLeakage,
    };
  });
  ok(
    "Streamdown renders incomplete fenced code block safely without unclosed syntax corruption or DOM leakage",
    streamdownVerification.ok,
    JSON.stringify(streamdownVerification),
  );

  // 3. Giant Rejection-Row Anchor Layout & Bounded Viewport Overflow Verification
  const giantRejectionReason = "synthesis JSON did not parse: EOF while parsing a value at line 1 column 2000 " + "x".repeat(2000);

  await page.evaluate((rejectedReasonText) => {
    window.__workflowVerification?.clearMessages?.();
    window.__workflowVerification?.injectTimelineMessage?.({
      id: "msg-rejection-layout-test",
      role: "assistant",
      content: "I encountered an error executing synthesis.",
      status: "ready",
      createdAt: Date.now(),
      toolTimeline: {
        schemaVersion: 1,
        host: { messageId: "msg-rejection-layout-test", source: "chat", requestId: "req-rej-1" },
        items: [
          {
            kind: "toolGroup",
            id: "group-rej-1",
            title: "Ran 1 command",
            tools: [
              {
                toolCallId: "call-rej-1",
                toolName: "run_command",
                status: "failed",
                error: "synthesis JSON error",
              },
            ],
          },
          {
            kind: "anchor",
            id: "anchor-rejection-test",
            anchor: {
              segmentIndex: 1,
              status: "rejected",
              rejectedReason: rejectedReasonText,
              toolCallCount: 5,
              evidenceRefCount: 3,
              contextPressureAtCreation: 49,
            },
          },
        ],
      },
    });
  }, giantRejectionReason);

  // Open Task Work row if collapsed
  await page.waitForSelector('[data-tool-timeline-task-work="true"]', { timeout: 15_000 });
  await page.click('[data-tool-timeline-task-work="true"]');

  // Explicitly wait for the actual synthesis rejection reason DOM element rendered by AnchorRow
  await page.waitForSelector("[data-synthesis-rejection-reason]", { timeout: 15_000 });

  const anchorRowVerification = await page.evaluate(() => {
    const reasonEl = document.querySelector("[data-synthesis-rejection-reason]");
    const text = reasonEl ? reasonEl.textContent || "" : "";
    return {
      exists: Boolean(reasonEl),
      isTruncated: text.length <= 185, // inlineEventPreview truncates 2000 chars to 180 + "..."
      previewText: text.slice(0, 50),
    };
  });
  ok(
    "AnchorRow renders synthesis rejection reason element and truncates 2000-char string via inlineEventPreview",
    anchorRowVerification.exists && anchorRowVerification.isTruncated,
    `preview: ${anchorRowVerification.previewText}`,
  );

  for (const width of [1600, 1000, 700]) {
    await page.setViewport({ width, height: 900 });

    const layoutVerification = await page.evaluate(() => {
      const reasonEl = document.querySelector("[data-synthesis-rejection-reason]");
      const pageScrollWidth = document.documentElement.scrollWidth;
      const pageClientWidth = document.documentElement.clientWidth;
      const noOverflow = pageScrollWidth <= pageClientWidth + 1;

      return {
        hasReasonEl: Boolean(reasonEl),
        noOverflow,
        scrollWidth: pageScrollWidth,
        clientWidth: pageClientWidth,
      };
    });

    ok(
      `giant AnchorRow synthesis rejection reason remains bounded with no horizontal page overflow at ${width}px`,
      layoutVerification.hasReasonEl && layoutVerification.noOverflow,
      `scrollWidth: ${layoutVerification.scrollWidth}, clientWidth: ${layoutVerification.clientWidth}`,
    );
  }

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
console.log("rendering stack browser verification passed");
