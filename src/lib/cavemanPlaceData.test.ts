import { afterEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { invoke, isTauri } from "@tauri-apps/api/core";

vi.mock("@tauri-apps/api/core", async (original) => ({
  ...await original<typeof import("@tauri-apps/api/core")>(),
  invoke: vi.fn(),
  isTauri: vi.fn(() => false),
}));
import {
  detailsFromOSM, getOpenPlaceDetails, getOpenPlacePreview, matchOpenStreetMapPlace,
  placeLookupName, safePlaceUrl, getOpenPlaceLargePhoto, getWikipediaPlaceSummary, rankCommonsPhotos,
  verifiedMapLocation,
} from "./cavemanPlaceData";
import { placeCardFields, placePhoneHref } from "../components/chat/CavemanPlacePopup";

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
  vi.mocked(isTauri).mockReturnValue(false);
  vi.mocked(invoke).mockReset();
});

describe("Caveman open-data places", () => {
  it("moves only uniquely verified nearby point landmarks, never arbitrary candidates", () => {
    const model = { label: "Strawberry Fields", latitude: 40.7733, longitude: -73.9772 };
    const verifiedLocation = { latitude: 40.77556, longitude: -73.97472,
      wikidataId: "Q1156980", source: "Wikidata" as const };
    expect(verifiedMapLocation(model, { verifiedLocation })).toMatchObject({
      latitude: 40.77556, longitude: -73.97472,
    });
    expect(verifiedMapLocation(model, { verifiedLocation })!.distanceMeters).toBeGreaterThan(250);
    expect(verifiedMapLocation(model, { verifiedLocation })!.distanceMeters).toBeLessThan(1000);
    expect(verifiedMapLocation(model, { verifiedLocation: { ...verifiedLocation, latitude: 40.8 } })).toBeNull();
    expect(verifiedMapLocation(model, { verifiedLocation: { ...verifiedLocation, wikidataId: "not-a-Q-id" } })).toBeNull();
    expect(verifiedMapLocation(model, { verifiedLocation: { ...verifiedLocation, latitude: NaN } })).toBeNull();
    expect(verifiedMapLocation(model, { description: "Nearest unrelated landmark" })).toBeNull();
    expect(verifiedMapLocation(model, null)).toBeNull();
  });

  it("uses verified positions and linked OSM identities to enrich incorrectly positioned map stops", async () => {
    vi.mocked(isTauri).mockReturnValue(true);
    const point = { label: "Strawberry Fields", latitude: 40.7733, longitude: -73.9772 };
    vi.mocked(invoke).mockResolvedValueOnce({
      status: "ok",
      verifiedLocation: {
        latitude: 40.77556, longitude: -73.97472, wikidataId: "Q1156980", source: "Wikidata",
      },
      description: "Memorial to John Lennon",
      descriptionSource: "Wikidata",
      photos: [{ imageUrl: "https://upload.wikimedia.org/strawberry.jpg",
        photoPageUrl: "https://commons.wikimedia.org/wiki/File:Strawberry.jpg",
        photoCredit: "Photographer · CC BY-SA 4.0" }],
    });
    const queriedLocations: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (raw: string) => {
      const url = new URL(String(raw));
      if (!url.hostname.includes("overpass")) {
        return { ok: true, json: async () => ({ entities: {} }) };
      }
      const query = url.searchParams.get("data") ?? "";
      queriedLocations.push(query);
      // The first OSM lookup starts concurrently, before the Wikidata result
      // becomes available. The corrected lookup follows only if needed.
      if (query.includes("around:120,40.7733,-73.9772")) {
        return { ok: true, json: async () => ({ elements: [] }) };
      }
      expect(query).toContain("around:120,40.77556,-73.97472");
      return { ok: true, json: async () => ({ elements: [
        { type: "node", id: 99, tags: { name: "Strawberry Fields", wikidata: "Q999999",
          description: "Wrong entity" } },
        { type: "node", id: 4815674630, tags: {
          name: "Strawberry Fields memorial", wikidata: "Q1156980",
          historic: "memorial", description: "Verified memorial",
        } },
      ] }) };
    }));
    const details = await getOpenPlaceDetails(point);
    expect(details?.verifiedLocation?.wikidataId).toBe("Q1156980");
    expect(details?.osmUrl).toBe("https://www.openstreetmap.org/node/4815674630");
    expect(details?.description).toBe("Memorial to John Lennon");
    expect(details?.photos).toHaveLength(1);
    expect(queriedLocations).toHaveLength(2);
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(invoke).toHaveBeenCalledWith("place_media_lookup", {
      label: "Strawberry Fields", latitude: point.latitude, longitude: point.longitude,
    });
  });
  it("permits every free place-data API in the native app's connect-src CSP", () => {
    const config = JSON.parse(readFileSync("src-tauri/tauri.conf.json", "utf8")) as {
      app: { security: { csp: string } };
    };
    const connect = config.app.security.csp.match(/connect-src\s+([^;]+);/)?.[1]?.split(/\s+/) ?? [];
    for (const origin of [
      "https://www.wikidata.org", "https://commons.wikimedia.org", "https://en.wikipedia.org",
    ]) {
      expect(connect).toContain(origin);
    }
  });
  it("prioritizes contemporary photography over plans while retaining credit and source", () => {
    const photos = ["1901-archive-plan", "Bethesda_Terrace_photo", "architectural-drawing"].map((name) => ({
      imageUrl: `https://upload.wikimedia.org/${name}.jpg`,
      photoPageUrl: `https://commons.wikimedia.org/wiki/File:${name}.jpg`,
      photoCredit: "Photographer · CC BY-SA 4.0",
    }));
    expect(rankCommonsPhotos(photos).map((photo) => photo.photoPageUrl)).toEqual([
      photos[1]!.photoPageUrl, photos[0]!.photoPageUrl, photos[2]!.photoPageUrl,
    ]);
  });

  it("loads a larger Commons image only on demand, without synthesizing a thumbnail URL", async () => {
    const photo = {
      imageUrl: "https://upload.wikimedia.org/thumb.jpg",
      photoPageUrl: "https://commons.wikimedia.org/wiki/File:Photo.jpg",
      photoCredit: "Photographer · CC BY 4.0",
    };
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      expect(new URL(String(url)).searchParams.get("iiurlwidth")).toBe("1800");
      return { ok: true, json: async () => ({ query: { pages: {
        "1": { imageinfo: [{ thumburl: "https://upload.wikimedia.org/larger.jpg" }] },
      } } }) };
    }));
    expect(await getOpenPlaceLargePhoto(photo)).toBe("https://upload.wikimedia.org/larger.jpg");
  });

  it("retrieves a concise, sourced Wikipedia introduction from a matched article title", async () => {
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      const request = new URL(String(url));
      expect(request.searchParams.get("titles")).toBe("Bethesda Terrace and Fountain");
      return { ok: true, json: async () => ({ query: { pages: { "1": {
        extract: "Bethesda Terrace is a two-level terrace in Central Park. Its fountain features the Angel of the Waters statue. It overlooks the Lake. A much longer section should not be included.",
      } } } }) };
    }));
    const summary = await getWikipediaPlaceSummary("Bethesda Terrace and Fountain");
    expect(summary).toContain("Angel of the Waters");
    expect(summary).not.toContain("much longer");
  });

  it("shares the native agent media service with selected map POIs and keeps attribution", async () => {
    vi.mocked(isTauri).mockReturnValue(true);
    vi.mocked(invoke).mockResolvedValueOnce({
      description: "A landmark overlooking Central Park's lake with a celebrated fountain.",
      descriptionSource: "Wikipedia",
      wikipediaUrl: "https://en.wikipedia.org/wiki/Bethesda_Terrace",
      photos: [{
        imageUrl: "https://upload.wikimedia.org/terrace.jpg",
        photoPageUrl: "https://commons.wikimedia.org/wiki/File:Terrace.jpg",
        photoCredit: "Photographer · CC BY-SA 4.0",
      }],
    });
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      const request = new URL(String(url));
      if (request.hostname.includes("overpass")) throw new Error("Overpass unavailable");
      if (request.searchParams.get("action") === "wbsearchentities") return {
        ok: true, json: async () => ({ search: [] }),
      };
      return { ok: true, json: async () => ({ query: { pages: {} } }) };
    }));
    const point = { label: "5 · Bethesda Terrace", latitude: 40.7738, longitude: -73.9709 };
    const details = await getOpenPlaceDetails(point);
    expect(invoke).toHaveBeenCalledWith("place_media_lookup", {
      label: "Bethesda Terrace", latitude: point.latitude, longitude: point.longitude,
    });
    expect(details).toMatchObject({
      descriptionSource: "Wikipedia",
      photoCredit: "Photographer · CC BY-SA 4.0",
      imageUrl: "https://upload.wikimedia.org/terrace.jpg",
    });
    expect(invoke).toHaveBeenCalledTimes(1);
    await getOpenPlacePreview(point);
    expect(invoke).toHaveBeenCalledTimes(1);
  });

  it("restores sourced photos and descriptions after renderer restart without another Wikimedia lookup", async () => {
    const items = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => items.get(key) ?? null,
      setItem: (key: string, value: string) => { items.set(key, value); },
    });
    vi.resetModules();
    const api = await import("@tauri-apps/api/core");
    vi.mocked(api.isTauri).mockReturnValue(true);
    vi.mocked(api.invoke).mockResolvedValueOnce({
      status: "ok", description: "Memorial to John Lennon", descriptionSource: "Wikidata",
      photos: [{ imageUrl: "https://upload.wikimedia.org/landmark.jpg",
        photoPageUrl: "https://commons.wikimedia.org/wiki/File:Landmark.jpg",
        photoCredit: "Photographer · CC BY-SA 4.0" }],
      verifiedLocation: { latitude: 40.77556, longitude: -73.97472, wikidataId: "Q1156980", source: "Wikidata" },
    });
    const point = { label: "Strawberry Fields", latitude: 40.7733, longitude: -73.9772 };
    const before = await import("./cavemanPlaceData");
    expect(await before.getOpenPlacePreview(point)).toMatchObject({
      description: "Memorial to John Lennon",
    });
    expect(items.size).toBe(1);

    vi.resetModules();
    const restartedApi = await import("@tauri-apps/api/core");
    vi.mocked(restartedApi.isTauri).mockReturnValue(true);
    vi.mocked(restartedApi.invoke).mockClear();
    const after = await import("./cavemanPlaceData");
    expect(after.getCachedOpenPlacePreview(point)).toMatchObject({
      description: "Memorial to John Lennon",
      verifiedLocation: { wikidataId: "Q1156980" },
      photos: [expect.objectContaining({ photoCredit: "Photographer · CC BY-SA 4.0" })],
    });
    expect(await after.getOpenPlacePreview(point)).toMatchObject({
      description: "Memorial to John Lennon",
    });
    expect(restartedApi.invoke).not.toHaveBeenCalled();
  });

  it("does not erase credited photographs when a successful metadata refresh has no new photos", async () => {
    const items = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => items.get(key) ?? null,
      setItem: (key: string, value: string) => { items.set(key, value); },
    });
    vi.mocked(isTauri).mockReturnValue(true);
    const point = { label: "Remembered Landmark", latitude: 40.7124, longitude: -73.9941 };
    const photo = { imageUrl: "https://upload.wikimedia.org/original.jpg",
      photoPageUrl: "https://commons.wikimedia.org/wiki/File:Original.jpg",
      photoCredit: "Photographer · CC BY 4.0" };
    vi.mocked(invoke).mockResolvedValueOnce({ status: "ok", photos: [photo],
      description: "Sourced landmark description" })
      .mockResolvedValueOnce({ status: "ok", description: "Updated description", photos: [] });
    expect((await getOpenPlacePreview(point))?.photos).toEqual([photo]);
    expect(await getOpenPlacePreview(point, true)).toMatchObject({
      description: "Updated description", photos: [photo],
    });
  });
  it("shares in-flight native previews and retries incomplete results without caching failure", async () => {
    vi.mocked(isTauri).mockReturnValue(true);
    vi.mocked(invoke).mockResolvedValueOnce({ status: "rate_limited", message: "Try later" })
      .mockResolvedValueOnce({ status: "ok", photos: [{
        imageUrl: "https://upload.wikimedia.org/recovered.jpg",
        photoPageUrl: "https://commons.wikimedia.org/wiki/File:Recovered.jpg",
        photoCredit: "Photographer · CC BY-SA 4.0",
      }] });
    const point = { label: "Recovery Landmark", latitude: 40.71, longitude: -73.91 };
    const [first, second] = await Promise.all([getOpenPlacePreview(point), getOpenPlacePreview(point)]);
    expect(first).toEqual(second);
    expect(first?.status).toBe("rate_limited");
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(await getOpenPlacePreview(point)).toMatchObject({ status: "ok", imageUrl: "https://upload.wikimedia.org/recovered.jpg" });
    expect(invoke).toHaveBeenCalledTimes(2);
  });
  it("removes route indices only for searching, without changing numbered place names", () => {
    expect(placeLookupName("4 · Belvedere Castle")).toBe("Belvedere Castle");
    expect(placeLookupName("8 — Bethesda Terrace")).toBe("Bethesda Terrace");
    expect(placeLookupName("Stop 3: The Mall")).toBe("The Mall");
    expect(placeLookupName("Start — Central Park North")).toBe("Central Park North");
    expect(placeLookupName("Finish — Grand Army Plaza")).toBe("Grand Army Plaza");
    expect(placeLookupName("110th Street")).toBe("110th Street");
    expect(placeLookupName("Paris · Eiffel Tower")).toBe("Eiffel Tower");
    expect(placeLookupName("2 · Lyon · Place Bellecour")).toBe("Place Bellecour");
    expect(placeLookupName("Turin · Mole Antonelliana")).toBe("Mole Antonelliana");
    expect(placeLookupName("42nd Street")).toBe("42nd Street");
    expect(matchOpenStreetMapPlace("4 · Belvedere Castle", [
      { type: "node", id: 9, tags: { name: "Unrelated place" } },
      { type: "way", id: 10, tags: { name: "Belvedere Castle" } },
    ])?.id).toBe(10);
  });
  it("removes street-range captions from POI lookups while keeping actual landmark names", async () => {
    expect(placeLookupName("The Reservoir (86th–96th)")).toBe("The Reservoir");
    expect(placeLookupName("Bethesda Fountain & Terrace (72nd)")).toBe("Bethesda Fountain & Terrace");
    expect(placeLookupName("Great Lawn (79th-85th)")).toBe("Great Lawn");
    expect(placeLookupName("The Reservoir (86th — 96th)")).toBe("The Reservoir");
    expect(placeLookupName("North Woods (110th–101st Street)")).toBe("North Woods");
    expect(placeLookupName("Museum (1980–1990)")).toBe("Museum (1980–1990)");
    expect(placeLookupName("42nd Street")).toBe("42nd Street");
    expect(matchOpenStreetMapPlace("The Reservoir (86th–96th)", [
      { type: "way", id: 7, tags: { name: "Jacqueline Kennedy Onassis Reservoir" } },
      { type: "way", id: 8, tags: { name: "The Reservoir" } },
    ])?.id).toBe(8);
    vi.mocked(isTauri).mockReturnValue(true);
    vi.mocked(invoke).mockResolvedValueOnce({ status: "ok", photos: [] });
    const point = { label: "The Reservoir (86th–96th)", latitude: 40.786, longitude: -73.96 };
    await getOpenPlacePreview(point);
    expect(invoke).toHaveBeenCalledWith("place_media_lookup", {
      label: "The Reservoir", latitude: point.latitude, longitude: point.longitude,
    });
  });
  it("passes a Bethesda POI to native lookup without the street caption", async () => {
    vi.mocked(isTauri).mockReturnValue(true);
    vi.mocked(invoke).mockResolvedValueOnce({ status: "ok", photos: [] });
    const point = { label: "Bethesda Fountain & Terrace (72nd)", latitude: 40.77395, longitude: -73.97085 };
    await getOpenPlacePreview(point);
    expect(invoke).toHaveBeenCalledWith("place_media_lookup", {
      label: "Bethesda Fountain & Terrace", latitude: point.latitude, longitude: point.longitude,
    });
  });
  it("uses the city qualifier if a compound map label has an otherwise generic landmark name", async () => {
    vi.mocked(isTauri).mockReturnValue(true);
    vi.mocked(invoke).mockResolvedValueOnce(null).mockResolvedValueOnce({
      status: "ok", description: "Florence Cathedral", photos: [{
        imageUrl: "https://example.org/florence.jpg", photoPageUrl: "https://example.org/source",
        photoCredit: "Photographer · CC BY-SA 4.0",
      }],
    });
    const result = await getOpenPlacePreview({ label: "Florence · Cathedral", latitude: 43.7731, longitude: 11.256 });
    expect(invoke).toHaveBeenNthCalledWith(1, "place_media_lookup", { label: "Cathedral", latitude: 43.7731, longitude: 11.256 });
    expect(invoke).toHaveBeenNthCalledWith(2, "place_media_lookup", { label: "Florence Cathedral", latitude: 43.7731, longitude: 11.256 });
    expect(result?.description).toBe("Florence Cathedral");
  });

  it("preloads a numbered landmark photo using its canonical name", async () => {
    const requested: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      const value = String(url);
      requested.push(value);
      if (value.includes("wbsearchentities")) return { ok: true, json: async () => ({ search: [
        { id: "Q55", label: "Belvedere Castle", description: "landmark in Central Park" },
      ] }) };
      if (value.includes("wbgetentities")) return { ok: true, json: async () => ({ entities: {
        Q55: { claims: {
          P625: [{ mainsnak: { datavalue: { value: { latitude: 40.779, longitude: -73.969 } } } }],
          P18: [{ mainsnak: { datavalue: { value: "Belvedere.jpg" } } }],
        } },
      } }) };
      if (value.includes("commons.wikimedia.org")) return { ok: true, json: async () => ({ query: {
        pages: { "1": { imageinfo: [{
          thumburl: "https://upload.wikimedia.org/belvedere.jpg",
          descriptionurl: "https://commons.wikimedia.org/wiki/File:Belvedere.jpg",
          extmetadata: { Artist: { value: "Example photographer" }, LicenseShortName: { value: "CC BY-SA 4.0" } },
        }] } },
      } }) };
      throw new Error(`Unexpected URL: ${value}`);
    }));
    const result = await getOpenPlacePreview({ label: "4 · Belvedere Castle", latitude: 40.779, longitude: -73.969 });
    expect(new URL(requested[0]!).searchParams.get("search")).toBe("Belvedere Castle");
    expect(result).toMatchObject({
      imageUrl: "https://upload.wikimedia.org/belvedere.jpg",
      photoCredit: "Photo: Example photographer · CC BY-SA 4.0",
    });
    expect(requested).toHaveLength(3);
  });

  it("matches an exact named OSM element rather than a nearby unrelated place", () => {
    const other = { type: "node" as const, id: 20, tags: { name: "Unrelated restaurant", phone: "555-9999" } };
    const correct = { type: "way" as const, id: 30, tags: {
      name: "Bethesda Terrace", historic: "monument", opening_hours: "24/7",
      "addr:street": "Central Park", website: "https://example.org/terrace", phone: "+1 212 555 0123",
    } };
    expect(matchOpenStreetMapPlace("Bethesda Terrace", [other, correct])).toEqual(correct);
    expect(matchOpenStreetMapPlace("The Other Terrace", [other, correct])).toBeUndefined();
    expect(detailsFromOSM(correct)).toMatchObject({
      category: "Monument", openingHours: "24/7", websiteUrl: "https://example.org/terrace",
      phone: "+1 212 555 0123", osmUrl: "https://www.openstreetmap.org/way/30",
    });
    expect(detailsFromOSM({ type: "way", id: 31, tags: {
      name: "Bethesda Terrace", wikipedia: "en:Bethesda Terrace and Fountain",
    } })).toMatchObject({
      wikipediaTitle: "Bethesda Terrace and Fountain",
      wikipediaUrl: "https://en.wikipedia.org/wiki/Bethesda_Terrace_and_Fountain",
    });
  });

  it("does not expose a broken external map-navigation URL and validates links and phone numbers", () => {
    expect(safePlaceUrl("javascript:alert(1)")).toBeUndefined();
    expect(placePhoneHref("+1 (212) 555-0199")).toBe("tel:+12125550199");
    expect(placePhoneHref("1;alert(1)")).toBeUndefined();
    expect(placeCardFields({ label: "Park", latitude: 40, longitude: -73 }, { category: "Park" }).rating)
      .toBeUndefined();
    expect(placeCardFields({ label: "Park", latitude: 40, longitude: -73 }, { category: "Park" }))
      .not.toHaveProperty("directionsUrl");
  });

  it("fetches a single selected POI, keeps Commons author/license credit and caches the result", async () => {
    const calls: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      calls.push(String(url));
      if (String(url).includes("overpass")) {
        return { ok: true, json: async () => ({ elements: [
          { type: "node", id: 1, tags: { name: "Other", tourism: "museum" } },
          { type: "way", id: 42, tags: { name: "Sample Terrace", tourism: "attraction", wikimedia_commons: "File:Sample.png" } },
        ] }) };
      }
      if (String(url).includes("commons.wikimedia.org")) {
        return { ok: true, json: async () => ({ query: { pages: { "123": { imageinfo: [{
          thumburl: "https://upload.wikimedia.org/example.jpg",
          descriptionurl: "https://commons.wikimedia.org/wiki/File:Sample.png",
          extmetadata: { Artist: { value: "<b>Example Photographer</b>" }, LicenseShortName: { value: "CC BY-SA 4.0" } },
        }] } } } }) };
      }
      if (String(url).includes("wbsearchentities")) {
        return { ok: true, json: async () => ({ search: [] }) };
      }
      throw new Error(`Unexpected request ${url}`);
    }));
    const place = { label: "Sample Terrace", latitude: 40.77, longitude: -73.97 };
    const first = await getOpenPlaceDetails(place);
    const second = await getOpenPlaceDetails(place);
    expect(first).toMatchObject({
      category: "Attraction", imageUrl: "https://upload.wikimedia.org/example.jpg",
      photoCredit: "Photo: Example Photographer · CC BY-SA 4.0",
      photoPageUrl: "https://commons.wikimedia.org/wiki/File:Sample.png",
    });
    expect(second).toEqual(first);
    expect(calls).toHaveLength(4);
    expect(calls[0]).toContain("overpass");
    expect(calls).toContainEqual(expect.stringContaining("commons.wikimedia.org"));
  });

  it("falls back to a coordinate-matched Wikidata landmark photo when Overpass fails", async () => {
    const calls: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      const value = String(url);
      calls.push(value);
      if (value.includes("overpass")) throw new Error("Server unavailable");
      if (value.includes("wbsearchentities")) return { ok: true, json: async () => ({ search: [
        { id: "Q1", label: "Example Fountain", description: "landmark" },
        { id: "Q2", label: "Example Fountain", description: "public fountain" },
      ] }) };
      if (value.includes("wbgetentities")) return { ok: true, json: async () => ({ entities: {
        Q1: { claims: { P625: [{ mainsnak: { datavalue: { value: { latitude: 41.0, longitude: -74.0 } } } }],
          P18: [{ mainsnak: { datavalue: { value: "wrong.jpg" } } }] } },
        Q2: { claims: { P625: [{ mainsnak: { datavalue: { value: { latitude: 40.77, longitude: -73.97 } } } }],
          P18: [{ mainsnak: { datavalue: { value: "right.jpg" } } }] } },
      } }) };
      if (value.includes("commons.wikimedia.org")) {
        expect(value).toContain("right.jpg");
        return { ok: true, json: async () => ({ query: { pages: { "1": { imageinfo: [{
          thumburl: "https://thumb.wikimedia.org/right.jpg",
          descriptionurl: "https://commons.wikimedia.org/wiki/File:Right.jpg",
          extmetadata: { LicenseShortName: { value: "CC0" } },
        }] } } } }) };
      }
      throw new Error("Unexpected URL");
    }));
    const result = await getOpenPlaceDetails({ label: "Example Fountain", latitude: 40.77, longitude: -73.97 });
    expect(result).toMatchObject({
      imageUrl: "https://thumb.wikimedia.org/right.jpg",
      photoCredit: "Wikimedia Commons · CC0",
      description: "public fountain",
      wikidataUrl: "https://www.wikidata.org/wiki/Q2",
    });
    expect(calls).toHaveLength(4);
  });

  it("enriches a reservoir marker on the shore with the landmark's actual centroid photo", async () => {
    const calls: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      const value = String(url);
      calls.push(value);
      if (value.includes("overpass")) throw new Error("Overpass unavailable");
      if (value.includes("wbsearchentities")) return { ok: true, json: async () => ({ search: [{
        id: "Q1190219", label: "Jacqueline Kennedy Onassis Reservoir",
        description: "reservoir in Central Park, New York City, United States",
      }] }) };
      if (value.includes("wbgetentities")) return { ok: true, json: async () => ({ entities: {
        Q1190219: { claims: {
          P625: [{ mainsnak: { datavalue: { value: { latitude: 40.785088888889, longitude: -73.960475 } } } }],
          P18: [{ mainsnak: { datavalue: { value: "Jacqueline Kennedy Onassis Reservoir.jpg" } } }],
        } },
      } }) };
      if (value.includes("commons.wikimedia.org")) return { ok: true, json: async () => ({ query: { pages: {
        "1": { imageinfo: [{
          thumburl: "https://thumb.wikimedia.org/Reservoir.jpg",
          descriptionurl: "https://commons.wikimedia.org/wiki/File:Jacqueline_Kennedy_Onassis_Reservoir.jpg",
          extmetadata: { LicenseShortName: { value: "CC BY 2.0" }, Artist: { value: "Photographer" } },
        }] },
      } } }) };
      throw new Error("Unexpected request");
    }));
    const result = await getOpenPlaceDetails({ label: "Jacqueline Kennedy Onassis Reservoir",
      latitude: 40.78, longitude: -73.962 });
    expect(result).toMatchObject({
      description: "reservoir in Central Park, New York City, United States",
      imageUrl: "https://thumb.wikimedia.org/Reservoir.jpg",
      wikidataUrl: "https://www.wikidata.org/wiki/Q1190219",
      photoCredit: "Photo: Photographer · CC BY 2.0",
    });
    expect(calls).toHaveLength(4);
  });

  it("retains a matched Wikidata description when the photograph cannot load", async () => {
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      const value = String(url);
      if (value.includes("overpass")) throw new Error("offline");
      if (value.includes("wbsearchentities")) return { ok: true, json: async () => ({ search: [{
        id: "Q100", label: "Example Lake", description: "lake near a city",
      }] }) };
      if (value.includes("wbgetentities")) return { ok: true, json: async () => ({ entities: {
        Q100: { claims: { P625: [{ mainsnak: { datavalue: { value: {
          latitude: 40.700, longitude: -73.900,
        } } } }] } },
      } }) };
      throw new Error("Unexpected URL");
    }));
    const result = await getOpenPlaceDetails({ label: "Example Lake", latitude: 40.701, longitude: -73.90 });
    expect(result).toEqual({ description: "lake near a city", descriptionSource: "Wikidata",
      wikidataUrl: "https://www.wikidata.org/wiki/Q100" });
  });

  it("preloads Wikimedia metadata without hitting Overpass, and caches the preview", async () => {
    const calls: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      const value = String(url);
      calls.push(value);
      if (value.includes("wbsearchentities")) return { ok: true, json: async () => ({ search: [] }) };
      if (value.includes("en.wikipedia.org")) return { ok: true, json: async () => ({ query: { pages: {} } }) };
      throw new Error(`Unexpected request: ${value}`);
    }));
    const place = { label: "Preload Example", latitude: 40.7, longitude: -73.9 };
    expect(await getOpenPlacePreview(place)).toBeNull();
    expect(await getOpenPlacePreview(place)).toBeNull();
    expect(calls).toHaveLength(2);
    expect(calls[0]).not.toContain("overpass");
  });

  it("preserves photo attribution and text fields without providing map-navigation actions", () => {
    const fields = placeCardFields(
      { label: "<script>text</script>", latitude: 40.7, longitude: -73.9 },
      { category: "Landmark", imageUrl: "https://upload.wikimedia.org/img.jpg",
        photoPageUrl: "https://commons.wikimedia.org/wiki/File:Photo.jpg",
        photoCredit: "Photo: Jane · CC BY-SA 4.0", description: "Historical place" },
    );
    expect(fields.label).toBe("<script>text</script>");
    expect(fields.photoCredit).toContain("CC BY-SA");
    expect(fields.description).toBe("Historical place");
    expect(fields).not.toHaveProperty("directionsUrl");
  });

  it("matches route qualifiers and compound labels without accepting unrelated neighbours", () => {
    expect(placeLookupName("Reservoir: northwest side")).toBe("Reservoir");
    expect(placeLookupName("North Woods (110th–101st Street)")).toBe("North Woods");
    expect(placeLookupName("Museum: The Collection")).toBe("Museum: The Collection");
    const woods = { type: "way" as const, id: 90, tags: { name: "North Woods" } };
    expect(matchOpenStreetMapPlace("The Loch / North Woods", [woods])).toEqual(woods);
    expect(matchOpenStreetMapPlace("The Loch / North Woods", [
      { type: "way", id: 91, tags: { name: "North Woods Cafe" } },
    ])).toBeUndefined();
  });

  it("checks every search candidate and accepts a verified alias near the waypoint", async () => {
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      const params = new URL(String(url)).searchParams;
      if (params.get("action") === "wbsearchentities") return { ok: true, json: async () => ({ search: [
        ...[201, 202, 203, 204].map((id) => ({ id: `Q${id}`, label: "Gallery Walk" })),
        { id: "Q205", label: "Example Park Promenade", match: { text: "Gallery Walk" } },
      ] }) };
      if (params.get("action") === "wbgetentities") return { ok: true, json: async () => ({ entities:
        Object.fromEntries([201, 202, 203, 204, 205].map((id) => [`Q${id}`, { claims: {
          P625: [{ mainsnak: { datavalue: { value: { latitude: id === 205 ? 40.75 : 51, longitude: -73.95 } } } }],
        } }])) }) };
      return { ok: true, json: async () => ({}) };
    }));
    expect(await getOpenPlacePreview({ label: "Gallery Walk", latitude: 40.75, longitude: -73.95 }))
      .toMatchObject({ wikidataUrl: "https://www.wikidata.org/wiki/Q205" });
  });

  it("resolves a qualified reservoir through nearby Wikipedia, never an unrelated nearby landmark", async () => {
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      const params = new URL(String(url)).searchParams;
      if (params.get("action") === "wbsearchentities") return { ok: true, json: async () => ({ search: [] }) };
      if (params.get("generator") === "geosearch") return { ok: true, json: async () => ({ query: { pages: {
        "1": { title: "Example Museum", pageprops: { wikibase_item: "Q301" } },
        "2": { title: "Example Memorial Reservoir", pageprops: { wikibase_item: "Q302" } },
      } } }) };
      if (params.get("action") === "wbgetentities") return { ok: true, json: async () => ({ entities: {
        Q302: { descriptions: { en: { value: "reservoir in a city park" } }, claims: {
          P625: [{ mainsnak: { datavalue: { value: { latitude: 40.785, longitude: -73.96 } } } }],
        } },
      } }) };
      throw new Error("Unexpected URL");
    }));
    expect(await getOpenPlacePreview({ label: "Reservoir: northwest side", latitude: 40.788, longitude: -73.96 }))
      .toMatchObject({ wikidataUrl: "https://www.wikidata.org/wiki/Q302" });
    expect(await getOpenPlacePreview({ label: "Unrelated Monument", latitude: 40.788, longitude: -73.96 })).toBeNull();
  });

  it("loads a bounded, deduplicated Commons gallery with a source and credit for each photograph", async () => {
    const photo = (name: string) => ({ title: `File:${name}.jpg`, imageinfo: [{
      thumburl: `https://upload.wikimedia.org/${name}.jpg`,
      descriptionurl: `https://commons.wikimedia.org/wiki/File:${name}.jpg`, mime: "image/jpeg",
      extmetadata: { Artist: { value: `Photographer ${name}` }, LicenseShortName: { value: "CC BY-SA 4.0" } },
    }] });
    vi.stubGlobal("fetch", vi.fn(async (url: string) => {
      const value = String(url);
      const params = new URL(value).searchParams;
      if (value.includes("overpass")) return { ok: true, json: async () => ({ elements: [] }) };
      if (params.get("action") === "wbsearchentities") return { ok: true, json: async () => ({ search: [
        { id: "Q401", label: "Gallery Castle", description: "castle" },
      ] }) };
      if (params.get("action") === "wbgetentities") return { ok: true, json: async () => ({ entities: { Q401: { claims: {
        P625: [{ mainsnak: { datavalue: { value: { latitude: 40.76, longitude: -73.94 } } } }],
        P18: ["First", "Second"].map((name) => ({ mainsnak: { datavalue: { value: `${name}.jpg` } } })),
        P373: [{ mainsnak: { datavalue: { value: "Gallery Castle" } } }],
      } } } }) };
      if (params.get("generator") === "search") {
        expect(params.get("gsrsearch")).toBe('deepcat:"Gallery Castle" intitle:"Gallery Castle" filetype:bitmap -intitle:replica -intitle:model');
        expect(params.get("gsrnamespace")).toBe("6");
        return { ok: true, json: async () => ({ query: { pages: {
          "1": photo("First"), "2": photo("Third"),
          "3": { imageinfo: [{ thumburl: "https://upload.wikimedia.org/no-source.jpg" }] },
          "4": { ...photo("Diagram"), imageinfo: [{ ...photo("Diagram").imageinfo[0], mime: "image/svg+xml" }] },
        } } }) };
      }
      if (value.includes("commons.wikimedia.org")) return { ok: true, json: async () => ({ query: { pages: {
        "1": photo("First"), "2": photo("Second"),
      } } }) };
      throw new Error("Unexpected URL");
    }));
    const result = await getOpenPlaceDetails({ label: "Gallery Castle", latitude: 40.76, longitude: -73.94 });
    expect(result?.photos?.map((photo) => photo.imageUrl)).toEqual([
      "https://upload.wikimedia.org/First.jpg", "https://upload.wikimedia.org/Second.jpg", "https://upload.wikimedia.org/Third.jpg",
    ]);
    expect(result?.photos?.every((photo) => photo.photoPageUrl && photo.photoCredit.includes("CC BY-SA"))).toBe(true);
    expect(result?.imageUrl).toBe(result?.photos?.[0]?.imageUrl);
    expect(placeCardFields({ label: "Gallery Castle", latitude: 40.76, longitude: -73.94 }, result).photos).toEqual(result?.photos);
  });

  it("respects Wikimedia backoff without caching a rate limit as a missing place", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.resetModules();
    const { getOpenPlacePreview: preview } = await import("./cavemanPlaceData");
    const fetchMock = vi.fn(async (url: string) => {
      const params = new URL(String(url)).searchParams;
      if (params.get("action") === "wbsearchentities") return { ok: true, json: async () => ({ search: [
        { id: "Q501", label: "Retry Monument" },
      ] }) };
      return { ok: true, json: async () => ({ entities: { Q501: { claims: {
        P625: [{ mainsnak: { datavalue: { value: { latitude: 40.74, longitude: -73.93 } } } }],
      } } } }) };
    });
    fetchMock.mockResolvedValueOnce({ ok: false, status: 429, headers: new Headers({ "Retry-After": "60" }) } as never);
    vi.stubGlobal("fetch", fetchMock);
    const place = { label: "Retry Monument", latitude: 40.74, longitude: -73.93 };
    expect(await preview(place)).toMatchObject({ status: "rate_limited", retryAfterSeconds: 60 });
    expect(await preview(place)).toMatchObject({ status: "rate_limited" });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(61000);
    expect(await preview(place)).toMatchObject({ wikidataUrl: "https://www.wikidata.org/wiki/Q501" });
  });

  it("retries one short Wikimedia throttle before giving up the preview", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.resetModules();
    const { getOpenPlacePreview: preview } = await import("./cavemanPlaceData");
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, json: async () => ({ search: [], query: { pages: {} } }) });
    fetchMock.mockResolvedValueOnce({ ok: false, status: 429, headers: new Headers({ "Retry-After": "1" }) });
    vi.stubGlobal("fetch", fetchMock);
    expect(await preview({ label: "Short Retry Park", latitude: 40.73, longitude: -73.93 })).toBeNull();
    expect(fetchMock).toHaveBeenCalledTimes(3);
  });
});
