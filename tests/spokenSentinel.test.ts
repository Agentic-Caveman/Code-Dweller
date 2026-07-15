import { describe, expect, test } from "bun:test";
import {
  SPOKEN_OPEN,
  SPOKEN_CLOSE,
  createSpokenSentinelRouter,
  stripSpokenBlocks,
  type SpokenSentinelSink,
} from "../src/lib/spokenSentinel";

/** Drive a router with a given token split and collect what each sink saw. */
function run(tokens: string[]) {
  const visible: string[] = [];
  const spoken: string[] = [];
  let starts = 0;
  let ends = 0;
  const sink: SpokenSentinelSink = {
    onVisible: (t) => visible.push(t),
    onSpokenStart: () => starts++,
    onSpokenDelta: (t) => spoken.push(t),
    onSpokenEnd: () => ends++,
  };
  const router = createSpokenSentinelRouter(sink);
  for (const token of tokens) router.push(token);
  router.finish();
  return {
    visible: visible.join(""),
    spoken: spoken.join(""),
    starts,
    ends,
    sawSpokenBlock: router.sawSpokenBlock(),
  };
}

describe("createSpokenSentinelRouter", () => {
  test("splits a whole-string spoken block from the prose", () => {
    const r = run([`${SPOKEN_OPEN}Hello there.${SPOKEN_CLOSE}# Answer\nBody.`]);
    expect(r.spoken).toBe("Hello there.");
    expect(r.visible).toBe("# Answer\nBody.");
    expect(r.starts).toBe(1);
    expect(r.ends).toBe(1);
    expect(r.sawSpokenBlock).toBe(true);
  });

  test("markers split across token boundaries are still detected", () => {
    // Open and close markers arrive char-by-char, interleaved with content.
    const full = `${SPOKEN_OPEN}Spoken words.${SPOKEN_CLOSE}Prose answer.`;
    const r = run(full.split(""));
    expect(r.spoken).toBe("Spoken words.");
    expect(r.visible).toBe("Prose answer.");
    expect(r.starts).toBe(1);
    expect(r.ends).toBe(1);
  });

  test("leading whitespace before the open marker is not shown", () => {
    const r = run([`\n\n${SPOKEN_OPEN}Say this.${SPOKEN_CLOSE}Written.`]);
    expect(r.spoken).toBe("Say this.");
    expect(r.visible).toBe("Written.");
  });

  test("no spoken block: everything is visible, nothing spoken", () => {
    const r = run(["Just ", "a plain ", "answer."]);
    expect(r.visible).toBe("Just a plain answer.");
    expect(r.spoken).toBe("");
    expect(r.starts).toBe(0);
    expect(r.sawSpokenBlock).toBe(false);
  });

  test("prose before the block stays visible, block still routes", () => {
    const r = run([`Intro. ${SPOKEN_OPEN}spoken${SPOKEN_CLOSE}outro`]);
    expect(r.visible).toBe("Intro. outro");
    expect(r.spoken).toBe("spoken");
  });

  test("unclosed block at end of turn flushes spoken and ends once", () => {
    const r = run([`${SPOKEN_OPEN}partial spoken with no close`]);
    expect(r.spoken).toBe("partial spoken with no close");
    expect(r.visible).toBe("");
    expect(r.starts).toBe(1);
    expect(r.ends).toBe(1);
  });

  test("a literal close-marker prefix inside spoken text is not truncated", () => {
    // The spoken text legitimately contains "⟦" that is not a close marker.
    const r = run([`${SPOKEN_OPEN}math uses ⟦ brackets${SPOKEN_CLOSE}done`]);
    expect(r.spoken).toBe("math uses ⟦ brackets");
    expect(r.visible).toBe("done");
  });
});

describe("stripSpokenBlocks", () => {
  test("removes a closed block and trims leading blank space", () => {
    expect(stripSpokenBlocks(`${SPOKEN_OPEN}say${SPOKEN_CLOSE}\n\nAnswer`)).toBe("Answer");
  });

  test("drops an unclosed trailing block", () => {
    expect(stripSpokenBlocks(`Answer first ${SPOKEN_OPEN}say more`)).toBe("Answer first ");
  });

  test("passes through text with no markers unchanged", () => {
    expect(stripSpokenBlocks("plain answer")).toBe("plain answer");
  });

  test("clears orphaned close markers", () => {
    expect(stripSpokenBlocks(`answer${SPOKEN_CLOSE}`)).toBe(`answer`);
  });
});
