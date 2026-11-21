import { afterEach, describe, expect, it, vi } from "vitest";
import { loadMapPlacePreviews, placeRateLimitDelayMs } from "./cavemanPlacePreviewQueue";
import type { MapPlaceLocation, OpenPlaceDetails } from "./cavemanPlaceData";

const places: MapPlaceLocation[] = [
  { label: "One", latitude: 40.77, longitude: -73.97 },
  { label: "Two", latitude: 40.78, longitude: -73.98 },
];

afterEach(() => vi.restoreAllMocks());

describe("map POI preview retries", () => {
  it("respects server cooldown, retries only the limited point, and keeps processing others", async () => {
    let now = 1000;
    vi.spyOn(Date, "now").mockImplementation(() => now);
    const waits: number[] = [];
    const fetch = vi.fn(async (point: MapPlaceLocation, retry: boolean): Promise<OpenPlaceDetails> => {
      if (point.label === "One" && !retry) return { status: "rate_limited", retryAfterSeconds: 32 };
      return { status: "ok", description: point.label + (retry ? " retried" : "") };
    });
    const results: Array<[number, string | undefined, boolean]> = [];
    await loadMapPlacePreviews(places, fetch,
      (index, result, scheduled) => results.push([index, result?.status, scheduled]),
      new AbortController().signal,
      async (ms) => { waits.push(ms); now += ms; return true; });
    expect(fetch).toHaveBeenCalledTimes(3);
    expect(fetch.mock.calls.map(([point, retry]) => [point.label, retry])).toEqual([
      ["One", false], ["Two", false], ["One", true],
    ]);
    expect(results).toEqual([
      [0, "rate_limited", true], [1, "ok", false], [0, "ok", false],
    ]);
    expect(waits.some((ms) => ms >= 32_000)).toBe(true);
  });

  it("never exceeds three requests for a permanently rate-limited point", async () => {
    const fetch = vi.fn().mockResolvedValue({ status: "rate_limited", retryAfterSeconds: 10 });
    const scheduled: boolean[] = [];
    await loadMapPlacePreviews(places.slice(0, 1), fetch,
      (_, __, retry) => scheduled.push(retry), new AbortController().signal,
      async () => true);
    expect(fetch).toHaveBeenCalledTimes(3);
    expect(scheduled).toEqual([true, true, false]);
  });

  it("cancels outstanding retries when the map unmounts", async () => {
    const controller = new AbortController();
    const fetch = vi.fn().mockResolvedValue({ status: "rate_limited", retryAfterSeconds: 60 });
    const wait = vi.fn(async () => { controller.abort(); return false; });
    await loadMapPlacePreviews(places, fetch, () => {}, controller.signal, wait);
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(wait).toHaveBeenCalledOnce();
  });

  it("does not retry missing results or successful cached previews", async () => {
    const fetch = vi.fn().mockResolvedValue(null);
    await loadMapPlacePreviews(places, fetch, () => {}, new AbortController().signal, async () => true);
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it("bounds malformed Retry-After values", () => {
    expect(placeRateLimitDelayMs({ status: "rate_limited", retryAfterSeconds: 0 })).toBe(10_000);
    expect(placeRateLimitDelayMs({ status: "rate_limited", retryAfterSeconds: 99999 })).toBe(600_000);
    expect(placeRateLimitDelayMs({ status: "rate_limited" })).toBe(60_000);
  });
});
