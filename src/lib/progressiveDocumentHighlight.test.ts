import { describe, expect, test } from "bun:test";
import { createProgressiveDocumentHighlight } from "./progressiveDocumentHighlight";
import { ensureLanguage, getHighlighter, shikiThemes } from "./shikiHighlighter";

const scheduleDrain = () => {
  const queue: Array<() => void> = [];
  return {
    schedule: (callback: () => void) => { queue.push(callback); },
    async drain() {
      // The grammar loads asynchronously; allow the first queued job to land.
      for (let attempts = 0; queue.length === 0 && attempts < 20; attempts++) {
        await new Promise((resolve) => setTimeout(resolve, 1));
      }
      let steps = 0;
      while (queue.length) {
        queue.shift()!();
        if (++steps > 200) throw new Error("unbounded highlighting schedule");
      }
      return steps;
    },
  };
};

describe("large Files syntax highlighting", () => {
  test("continues Rust grammar across bounded chunks, including multiline constructs", async () => {
    const lines = Array.from({ length: 380 }, (_, i) => `fn line_${i}() { let value = ${i}; }`);
    lines[125] = "/* block comment starts";
    for (let i = 126; i < 144; i++) lines[i] = `comment continues ${i}`;
    lines[144] = "comment ends */";
    lines[251] = 'let raw = r##"Rust raw string starts';
    for (let i = 252; i < 268; i++) lines[i] = `string content ${i}`;
    lines[268] = '"##;';
    const code = lines.join("\n");

    const highlighter = await getHighlighter();
    await ensureLanguage("rust");
    const expected = highlighter.codeToTokens(code, { lang: "rust", theme: shikiThemes[1] }).tokens;
    const actual: Array<Array<{ text: string; color: string }> | undefined> = new Array(lines.length);
    const scheduler = scheduleDrain();
    const batchSizes: number[] = [];
    const worker = createProgressiveDocumentHighlight(code, "rust", (start, batch) => {
      batchSizes.push(batch.length);
      batch.forEach((line, index) => { actual[start + index] = line; });
    }, scheduler.schedule);

    worker.requestThrough(32);
    await scheduler.drain();
    expect(actual[0]?.length).toBeGreaterThan(1);
    expect(actual[32]).toBeUndefined();

    worker.requestThrough(lines.length);
    await scheduler.drain();
    expect(batchSizes.length).toBeGreaterThan(2);
    expect(batchSizes.every((size) => size > 0 && size <= 128)).toBe(true);
    for (let i = 0; i < lines.length; i++) {
      expect(actual[i]?.map(({ text, color }) => ({ text, color }))).toEqual(
        expected[i].map((token) => ({ text: token.content, color: token.color ?? "" })),
      );
    }
    worker.dispose();
  });

  test("does not tokenize a huge source beyond the requested viewport or after disposal", async () => {
    const code = Array.from({ length: 5500 }, (_, i) => `fn number_${i}() { let text = "a sufficiently long value with symbols 12 + 42"; }`).join("\n");
    expect(code.length).toBeGreaterThan(400_000);
    const scheduler = scheduleDrain();
    const observed: Array<{ start: number; size: number }> = [];
    const worker = createProgressiveDocumentHighlight(code, "rust", (start, batch) => {
      observed.push({ start, size: batch.length });
    }, scheduler.schedule);

    worker.requestThrough(64);
    await scheduler.drain();
    expect(observed).toEqual([{ start: 0, size: 64 }]);
    worker.requestThrough(5000);
    // A queued (but no longer wanted) pass must not run after file switching.
    worker.dispose();
    await scheduler.drain();
    expect(observed).toEqual([{ start: 0, size: 64 }]);
  });
});
