import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { readPersistedPlaceMedia, savePersistedPlaceMedia } from "./persistedPlaceMedia";

const saved = new Map<string, string>();
beforeEach(() => {
  saved.clear();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => saved.get(key) ?? null,
    setItem: (key: string, value: string) => { saved.set(key, value); },
  });
});
afterEach(() => { vi.unstubAllGlobals(); vi.useRealTimers(); });

const photo = {
  imageUrl: "https://upload.wikimedia.org/strawberry.jpg",
  photoPageUrl: "https://commons.wikimedia.org/wiki/File:Strawberry.jpg",
  photoCredit: "Photographer · CC BY-SA 4.0",
};

describe("persistent sourced POI metadata", () => {
  it("restores photo credits, description and verified location without making a request", () => {
    const key = "strawberry fields:40.77330:-73.97720";
    savePersistedPlaceMedia(key, {
      status: "ok", description: "Memorial to John Lennon", descriptionSource: "Wikidata",
      photos: [photo], verifiedLocation: { latitude: 40.77556, longitude: -73.97472,
        wikidataId: "Q1156980", source: "Wikidata" },
    });
    const data = readPersistedPlaceMedia(key);
    expect(data).toMatchObject({
      status: "ok", description: "Memorial to John Lennon", photos: [photo],
      verifiedLocation: { wikidataId: "Q1156980" },
    });
    expect(saved.size).toBe(1);
  });

  it("survives module reload, simulating a Code Dweller renderer restart", async () => {
    savePersistedPlaceMedia("persisted-point", { status: "ok", photos: [photo],
      description: "The same verified landmark after restarting" });
    vi.resetModules();
    const restarted = await import("./persistedPlaceMedia");
    expect(restarted.readPersistedPlaceMedia("persisted-point")).toMatchObject({
      status: "ok", photos: [photo],
      description: "The same verified landmark after restarting",
    });
  });

  it("keeps existing sourced media if a refresh is rate limited", () => {
    savePersistedPlaceMedia("castle", { status: "ok", photos: [photo], description: "An old castle" });
    savePersistedPlaceMedia("castle", { status: "rate_limited", description: "Updated description" });
    expect(readPersistedPlaceMedia("castle")).toMatchObject({
      status: "rate_limited", photos: [photo], description: "Updated description",
    });
    savePersistedPlaceMedia("castle", { status: "ok", photos: [photo] });
    expect(readPersistedPlaceMedia("castle")).toMatchObject({
      status: "ok", photos: [photo], description: "Updated description",
    });
  });

  it("does not mix photographs when a verified Wikidata identity changes", () => {
    savePersistedPlaceMedia("same spot", {
      description: "First landmark", photos: [photo],
      verifiedLocation: { latitude: 40.7, longitude: -73.9, wikidataId: "Q1", source: "Wikidata" },
    });
    savePersistedPlaceMedia("same spot", {
      description: "Different entity",
      verifiedLocation: { latitude: 40.7, longitude: -73.9, wikidataId: "Q2", source: "Wikidata" },
    });
    expect(readPersistedPlaceMedia("same spot")).toMatchObject({
      description: "Different entity", verifiedLocation: { wikidataId: "Q2" },
    });
    expect(readPersistedPlaceMedia("same spot")?.photos).toBeUndefined();
  });

  it("does not persist empty failures, unsafe image URLs or invalid verification", () => {
    savePersistedPlaceMedia("empty", { status: "rate_limited" });
    savePersistedPlaceMedia("unsafe", {
      photos: [{ ...photo, imageUrl: "javascript:alert(1)" }],
    });
    expect(readPersistedPlaceMedia("empty")).toBeNull();
    expect(readPersistedPlaceMedia("unsafe")).toBeNull();
    savePersistedPlaceMedia("safe", {
      description: "Safe", verifiedLocation: { latitude: 91, longitude: 5,
        wikidataId: "Q1", source: "Wikidata" },
    });
    expect(readPersistedPlaceMedia("safe")?.verifiedLocation).toBeUndefined();
  });

  it("expires records and caps saved places so browser storage remains bounded", () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-11-01T00:00:00Z"));
    savePersistedPlaceMedia("old", { description: "Old data" });
    vi.setSystemTime(new Date("2026-12-02T00:00:00Z"));
    expect(readPersistedPlaceMedia("old")).toBeNull();
    for (let i = 0; i < 170; i++) savePersistedPlaceMedia(`place-${i}`, { description: `Place ${i}` });
    const entries = JSON.parse([...saved.values()][0]!) as Record<string, unknown>;
    expect(Object.keys(entries)).toHaveLength(160);
  });

  it("ignores corrupt browser storage and storage access failures", () => {
    saved.set("cd_verified_place_media_v1", "not json");
    expect(readPersistedPlaceMedia("old")).toBeNull();
    vi.stubGlobal("localStorage", {
      getItem: () => { throw new Error("disabled"); },
      setItem: () => { throw new Error("disabled"); },
    });
    expect(readPersistedPlaceMedia("none")).toBeNull();
    expect(() => savePersistedPlaceMedia("one", { description: "One" })).not.toThrow();
  });
});
