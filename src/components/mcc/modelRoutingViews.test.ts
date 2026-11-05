import { describe, expect, it } from "vitest";
import type { FrontierModelEndpoint } from "../../ipc/frontier";
import {
  DEFAULT_ROUTING_SORT,
  formatContext,
  formatPerMillion,
  hostHue,
  hostInitials,
  listPriceBefore,
  moveRank,
  nextSort,
  partitionEndpoints,
  sortEndpoints,
  toggleRank,
  uptimeTone,
} from "./modelRoutingViews";

function host(tag: string, overrides: Partial<FrontierModelEndpoint> = {}): FrontierModelEndpoint {
  return {
    tag,
    providerName: tag,
    inputPerMillion: 0.15,
    cachedInputPerMillion: 0.03,
    outputPerMillion: 0.5,
    contextLength: 1_048_576,
    uptimeLast30m: 99,
    ...overrides,
  };
}

describe("sortEndpoints", () => {
  it("orders cheapest input first by default", () => {
    const rows = sortEndpoints(
      [host("b", { inputPerMillion: 0.15 }), host("a", { inputPerMillion: 0.075 })],
      DEFAULT_ROUTING_SORT,
    );
    expect(rows.map((row) => row.tag)).toEqual(["a", "b"]);
  });

  it("keeps rows with no value at the bottom in both directions", () => {
    // An absent price is not a cheap one. Floating it to the top of an
    // ascending sort would present it as the best row on the screen.
    const rows = [host("known", { inputPerMillion: 0.15 }), host("unknown", { inputPerMillion: null })];
    expect(sortEndpoints(rows, { key: "input", direction: "asc" }).map((r) => r.tag)).toEqual([
      "known",
      "unknown",
    ]);
    expect(sortEndpoints(rows, { key: "input", direction: "desc" }).map((r) => r.tag)).toEqual([
      "known",
      "unknown",
    ]);
  });

  it("breaks price ties by provider name so the order is stable", () => {
    const rows = sortEndpoints(
      [host("zeta"), host("alpha")],
      { key: "input", direction: "asc" },
    );
    expect(rows.map((row) => row.tag)).toEqual(["alpha", "zeta"]);
  });

  it("sorts uptime highest first", () => {
    const rows = sortEndpoints(
      [host("flaky", { uptimeLast30m: 7.3 }), host("solid", { uptimeLast30m: 99.7 })],
      { key: "uptime", direction: "desc" },
    );
    expect(rows.map((row) => row.tag)).toEqual(["solid", "flaky"]);
  });
});

describe("nextSort", () => {
  it("flips direction when the active column is clicked again", () => {
    expect(nextSort({ key: "input", direction: "asc" }, "input")).toEqual({
      key: "input",
      direction: "desc",
    });
  });

  it("starts a new column at its own natural direction", () => {
    // Cheap-first for prices, best-first for uptime — not whatever the
    // previous column happened to be pointing at.
    expect(nextSort({ key: "input", direction: "desc" }, "uptime")).toEqual({
      key: "uptime",
      direction: "desc",
    });
    expect(nextSort({ key: "uptime", direction: "desc" }, "output")).toEqual({
      key: "output",
      direction: "asc",
    });
  });
});

describe("ranking", () => {
  it("appends an unranked host and drops a ranked one", () => {
    expect(toggleRank(["a"], "b")).toEqual(["a", "b"]);
    expect(toggleRank(["a", "b"], "a")).toEqual(["b"]);
  });

  it("moves a host within the ranking", () => {
    expect(moveRank(["a", "b", "c"], "c", -1)).toEqual(["a", "c", "b"]);
    expect(moveRank(["a", "b", "c"], "a", 1)).toEqual(["b", "a", "c"]);
  });

  it("refuses to move past either end instead of wrapping", () => {
    expect(moveRank(["a", "b"], "a", -1)).toEqual(["a", "b"]);
    expect(moveRank(["a", "b"], "b", 1)).toEqual(["a", "b"]);
  });

  it("keeps ranked hosts in rank order above the sorted rest", () => {
    // Rank is the whole point: a preference scattered through a price-sorted
    // table would not read as a ranking at all.
    const rows = [
      host("cheap", { inputPerMillion: 0.01 }),
      host("first", { inputPerMillion: 0.9 }),
      host("second", { inputPerMillion: 0.5 }),
    ];
    const { ranked, rest } = partitionEndpoints(rows, ["first", "second"], DEFAULT_ROUTING_SORT);
    expect(ranked.map((row) => row.tag)).toEqual(["first", "second"]);
    expect(rest.map((row) => row.tag)).toEqual(["cheap"]);
  });

  it("ignores a ranked tag that no longer serves the model", () => {
    const { ranked } = partitionEndpoints([host("live")], ["retired", "live"], DEFAULT_ROUTING_SORT);
    expect(ranked.map((row) => row.tag)).toEqual(["live"]);
  });
});

describe("formatting", () => {
  it("keeps enough precision to tell two real rates apart", () => {
    // $0.07125 and $0.075 are different hosts. Rounding to cents merges them.
    expect(formatPerMillion(0.07125)).toBe("$0.07125");
    expect(formatPerMillion(0.075)).toBe("$0.075");
    expect(formatPerMillion(0.01425)).toBe("$0.01425");
    expect(formatPerMillion(0.25)).toBe("$0.25");
    // A 67%-off output price. Four decimals renders this as $0.4999.
    expect(formatPerMillion(0.49995)).toBe("$0.49995");
    expect(formatPerMillion(1.4)).toBe("$1.4");
    expect(formatPerMillion(null)).toBe("—");
  });

  it("grosses a discounted price back up to list", () => {
    expect(listPriceBefore(0.075, 0.5)).toBeCloseTo(0.15, 10);
    expect(listPriceBefore(0.15, 0)).toBeNull();
    expect(listPriceBefore(null, 0.5)).toBeNull();
  });

  it("renders context ceilings compactly", () => {
    expect(formatContext(1_048_576)).toBe("1.05M");
    expect(formatContext(262_144)).toBe("262K");
    expect(formatContext(null)).toBe("—");
  });

  it("makes readable initials out of the names hosts actually have", () => {
    // The naive first-and-last-word rule renders these as "Z." and "IO".
    expect(hostInitials("Z.AI")).toBe("ZA");
    expect(hostInitials("DeepInfra")).toBe("DI");
    expect(hostInitials("GMICloud")).toBe("GM");
    expect(hostInitials("Io Net")).toBe("IN");
    expect(hostInitials("Sail Research")).toBe("SR");
    expect(hostInitials("Relace")).toBe("RE");
    expect(hostInitials("")).toBe("?");
  });

  it("gives a host the same hue every time", () => {
    expect(hostHue("Z.AI")).toBe(hostHue("Z.AI"));
    expect(hostHue("Z.AI")).not.toBe(hostHue("Fireworks"));
    expect(hostHue("Together")).toBeGreaterThanOrEqual(0);
    expect(hostHue("Together")).toBeLessThan(360);
  });

  it("bands uptime at the points a host stops being a safe first choice", () => {
    expect(uptimeTone(99.7)).toBe("green");
    expect(uptimeTone(95.7)).toBe("amber");
    expect(uptimeTone(7.3)).toBe("red");
    expect(uptimeTone(null)).toBe("muted");
  });
});
