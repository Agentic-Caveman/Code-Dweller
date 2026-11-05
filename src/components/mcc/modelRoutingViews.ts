import type { FrontierModelEndpoint } from "../../ipc/frontier";

/**
 * Sorting and ranking for the model routing panel.
 *
 * A model on OpenRouter is served by many hosts, and the prompt cache lives on
 * whichever one answered — so which host a conversation lands on decides
 * whether it can read its own cache. The ranking here is what gets sent as the
 * gateway's ordered provider preference: position matters, first is where the
 * conversation should land, the rest are fallbacks in order.
 *
 * Kept apart from the component so the ordering rules can be tested without
 * rendering a table.
 */

export type RoutingSortKey = "provider" | "input" | "cacheRead" | "output" | "context" | "uptime";
export type SortDirection = "asc" | "desc";

export interface RoutingSort {
  key: RoutingSortKey;
  direction: SortDirection;
}

/** Cheapest input first: the column a person opens this panel to compare. */
export const DEFAULT_ROUTING_SORT: RoutingSort = { key: "input", direction: "asc" };

/** Prices ascend by default (cheaper is better); everything else descends
 *  (more context, more uptime, both better). Provider name reads A-Z. */
export function defaultDirectionFor(key: RoutingSortKey): SortDirection {
  return key === "provider" || key === "input" || key === "cacheRead" || key === "output" ? "asc" : "desc";
}

/** Clicking the active column flips it; clicking a new one starts at that
 *  column's natural direction rather than inheriting the previous one. */
export function nextSort(current: RoutingSort, key: RoutingSortKey): RoutingSort {
  if (current.key === key) {
    return { key, direction: current.direction === "asc" ? "desc" : "asc" };
  }
  return { key, direction: defaultDirectionFor(key) };
}

function sortValue(endpoint: FrontierModelEndpoint, key: RoutingSortKey): number | string | null {
  switch (key) {
    case "provider":
      return endpoint.providerName.toLowerCase();
    case "input":
      return endpoint.inputPerMillion ?? null;
    case "cacheRead":
      return endpoint.cachedInputPerMillion ?? null;
    case "output":
      return endpoint.outputPerMillion ?? null;
    case "context":
      return endpoint.contextLength ?? null;
    case "uptime":
      return endpoint.uptimeLast30m ?? null;
  }
}

/** Sort a host list. Rows missing the sorted value sink to the bottom in both
 *  directions — an absent price is not a cheap one, and floating it to the top
 *  of an ascending sort would read as the best row on the screen. */
export function sortEndpoints(
  endpoints: FrontierModelEndpoint[],
  sort: RoutingSort,
): FrontierModelEndpoint[] {
  const factor = sort.direction === "asc" ? 1 : -1;
  return [...endpoints].sort((left, right) => {
    const a = sortValue(left, sort.key);
    const b = sortValue(right, sort.key);
    if (a === null && b === null) return left.providerName.localeCompare(right.providerName);
    if (a === null) return 1;
    if (b === null) return -1;
    if (typeof a === "string" || typeof b === "string") {
      return String(a).localeCompare(String(b)) * factor;
    }
    if (a === b) return left.providerName.localeCompare(right.providerName);
    return (a - b) * factor;
  });
}

/** Ranked hosts first in rank order, then everything else in the chosen sort.
 *  A ranking that stayed scattered through a sorted table would not read as a
 *  ranking, and the reorder controls would have nothing to sit beside. */
export function partitionEndpoints(
  endpoints: FrontierModelEndpoint[],
  order: string[],
  sort: RoutingSort,
): { ranked: FrontierModelEndpoint[]; rest: FrontierModelEndpoint[] } {
  const byTag = new Map(endpoints.map((endpoint) => [endpoint.tag, endpoint]));
  const ranked = order
    .map((tag) => byTag.get(tag))
    .filter((endpoint): endpoint is FrontierModelEndpoint => Boolean(endpoint));
  const rankedTags = new Set(ranked.map((endpoint) => endpoint.tag));
  return {
    ranked,
    rest: sortEndpoints(
      endpoints.filter((endpoint) => !rankedTags.has(endpoint.tag)),
      sort,
    ),
  };
}

/** Add an unranked host to the end of the ranking, or drop a ranked one. */
export function toggleRank(order: string[], tag: string): string[] {
  return order.includes(tag) ? order.filter((entry) => entry !== tag) : [...order, tag];
}

/** Move a ranked host one place up (-1) or down (+1). Out-of-range moves are
 *  no-ops so the first and last rows can keep their controls enabled-looking
 *  without the list wrapping around. */
export function moveRank(order: string[], tag: string, delta: number): string[] {
  const from = order.indexOf(tag);
  if (from < 0) return order;
  const to = from + delta;
  if (to < 0 || to >= order.length) return order;
  const next = [...order];
  const [moved] = next.splice(from, 1);
  next.splice(to, 0, moved);
  return next;
}

/** Per-million USD, at the precision the gateway publishes: `$0.07125` is a
 *  real and different price from `$0.075`, so rounding to cents would erase
 *  the distinction the panel exists to show. */
export function formatPerMillion(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "—";
  if (value === 0) return "$0";
  // Five decimals under a dollar. Four is not enough twice over: a cache-read
  // rate of $0.01425 becomes $0.0143, and a 67%-off output price of $0.49995
  // becomes $0.4999 — both different numbers from the ones being charged, in a
  // panel whose entire job is comparing them. Trailing zeros are trimmed, so
  // the extra precision costs nothing on the prices that do not need it.
  const fixed = value < 1 ? value.toFixed(5) : value.toFixed(2);
  return `$${fixed.replace(/0+$/, "").replace(/\.$/, "")}`;
}

/** The pre-promotion price, for the struck-through figure beside a discounted
 *  one. `discount` is the fraction off, so list is the paid price grossed up. */
export function listPriceBefore(
  paid: number | null | undefined,
  discount: number | null | undefined,
): number | null {
  if (paid === null || paid === undefined || !Number.isFinite(paid)) return null;
  if (!discount || discount <= 0 || discount >= 1) return null;
  return paid / (1 - discount);
}

export function formatContext(tokens: number | null | undefined): string {
  if (!tokens) return "—";
  if (tokens >= 1_000_000) {
    return `${(tokens / 1_000_000).toFixed(2).replace(/0+$/, "").replace(/\.$/, "")}M`;
  }
  return `${Math.round(tokens / 1000)}K`;
}

/**
 * Two letters for a host with no logo.
 *
 * The set of hosts is open-ended — OpenRouter lists 83 companies and adds more —
 * so a compile-time brand table is the wrong shape, and the logo cache resolves
 * publishers rather than inference hosts and answers nothing for any of them.
 * That leaves initials, which have to be good: the naive first-and-last-word
 * rule renders "Z.AI" as "Z." and "GMICloud" as "GM" only by accident.
 *
 * Letters only, so punctuation cannot reach the badge; a camel-case hump counts
 * as a word boundary, which is what separates DeepInfra into DI.
 */
export function hostInitials(name: string): string {
  const words = name
    .replace(/([a-z])([A-Z])/g, "$1 $2")
    .split(/[^A-Za-z0-9]+/)
    .filter(Boolean);
  if (words.length === 0) return "?";
  if (words.length === 1) {
    const letters = words[0].replace(/[^A-Za-z0-9]/g, "");
    return letters.slice(0, 2).toUpperCase() || "?";
  }
  return `${words[0][0]}${words[1][0]}`.toUpperCase();
}

/** A stable hue per host, so two dozen badges read as two dozen things rather
 *  than one colour repeated. Derived from the name, so a host keeps its colour
 *  across sessions and across models without anything being stored. */
export function hostHue(name: string): number {
  let hash = 0;
  for (let index = 0; index < name.length; index += 1) {
    hash = (hash * 31 + name.charCodeAt(index)) % 360;
  }
  return hash;
}

/** Green above 99%, amber above 95%, red below — the bands at which a host
 *  stops being a safe first preference. */
export function uptimeTone(uptime: number | null | undefined): "green" | "amber" | "red" | "muted" {
  if (uptime === null || uptime === undefined) return "muted";
  if (uptime >= 99) return "green";
  if (uptime >= 95) return "amber";
  return "red";
}
