import { describe, expect, test } from "bun:test";
import {
  readLiveDiffLayout,
  readLiveDiffWrap,
  writeLiveDiffLayout,
  writeLiveDiffWrap,
} from "./liveDiffPreferences";

function storage(initial: Record<string, string> = {}) {
  const values = new Map(Object.entries(initial));
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => void values.set(key, value),
  };
}

describe("Live Diff view preferences", () => {
  test("defaults to unified and no-wrap", () => {
    const local = storage();
    expect(readLiveDiffLayout(local)).toBe("unified");
    expect(readLiveDiffWrap(local)).toBe(false);
  });

  test("persists split and wrap across a remount/read", () => {
    const local = storage();
    writeLiveDiffLayout("split", local);
    writeLiveDiffWrap(true, local);
    expect(readLiveDiffLayout(local)).toBe("split");
    expect(readLiveDiffWrap(local)).toBe(true);
  });
});
