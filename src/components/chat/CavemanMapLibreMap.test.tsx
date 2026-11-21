import { afterEach, describe, expect, it, vi } from "vitest";
import { act } from "react";
import TestRenderer from "react-test-renderer";

vi.mock("maplibre-gl", () => ({
  setWorkerUrl: vi.fn(),
  Map: vi.fn(),
  Marker: vi.fn(),
  NavigationControl: vi.fn(),
  GlobeControl: vi.fn(),
  AttributionControl: vi.fn(),
  LngLatBounds: vi.fn(),
}));

vi.mock("../../lib/cavemanPlaceData", async (importOriginal) => ({
  ...await importOriginal<typeof import("../../lib/cavemanPlaceData")>(),
  getOpenPlaceDetails: vi.fn().mockResolvedValue(null),
  getOpenPlacePreview: vi.fn().mockResolvedValue(null),
  getOpenPlaceLargePhoto: vi.fn(async (photo: { imageUrl: string }) => photo.imageUrl),
}));

vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
vi.mock("../../lib/openSessionBrowserUrl", () => ({
  openUrlInSessionBrowser: vi.fn().mockResolvedValue(undefined),
}));

// The React test renderer has no DOM portal support. Preserve the modal's
// children so its real controls and state transitions can be exercised.
vi.mock("react-dom", async (importOriginal) => ({
  ...await importOriginal<typeof import("react-dom")>(),
  createPortal: (children: React.ReactNode) => children,
}));

import CavemanMapLibreMap, { inlinePlaceCardLayout } from "./CavemanMapLibreMap";
import { AttributionControl, Map as MapLibreMap, Marker, LngLatBounds } from "maplibre-gl";
import { getOpenPlaceDetails, getOpenPlacePreview } from "../../lib/cavemanPlaceData";
import type { OpenPlaceDetails } from "../../lib/cavemanPlaceData";
import { openUrl } from "@tauri-apps/plugin-opener";
import { openUrlInSessionBrowser } from "../../lib/openSessionBrowserUrl";
import { CavemanBrowserContext } from "./CavemanBrowserContext";

afterEach(() => {
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

describe("Caveman MapLibre expanded viewer", () => {
  it("fits only complete inline cards and reserves space for navigation", () => {
    expect(inlinePlaceCardLayout(864, 5)).toEqual({
      cardWidth: 256, visibleCount: 3, viewportWidth: 784,
    });
    const compact = inlinePlaceCardLayout(480, 5);
    expect(compact.visibleCount).toBe(1);
    expect(compact.viewportWidth).toBe(compact.cardWidth);
    expect(compact.viewportWidth + 72).toBeLessThanOrEqual(480);
    expect(inlinePlaceCardLayout(864, 2).visibleCount).toBe(2);
  });

  it("navigates all POI cards by arrows and pointer dragging without partial cards", async () => {
    const points = ["North", "Reservoir", "Great Lawn", "Bethesda", "South"].map((label, i) => ({
      label, latitude: 40.8 - i * 0.01, longitude: -73.96,
    }));
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      view = TestRenderer.create(<CavemanMapLibreMap points={points} connectPoints={false} />);
    });
    const strip = () => view.root.findByProps({ "aria-label": "Inline mapped places" });
    const trackX = () => {
      const track = strip().findAllByType("div").find(el => typeof el.props.style?.transform === "string");
      return track?.props.style.transform as string;
    };
    expect(strip().findAllByProps({ role: "listitem" })).toHaveLength(5);
    expect(view.root.findAllByProps({ "aria-label": "Previous mapped place" })).toHaveLength(0);
    expect(view.root.findAllByProps({ "aria-label": "Next mapped place" })).toHaveLength(1);
    const initial = trackX();
    await act(async () => view.root.findByProps({ "aria-label": "Next mapped place" }).props.onClick());
    expect(trackX()).not.toBe(initial);
    expect(view.root.findAllByProps({ "aria-label": "Previous mapped place" })).toHaveLength(1);
    await act(async () => {
      strip().props.onPointerDown({ button: 0, pointerId: 1, clientX: 300 });
      strip().props.onPointerMove({
        pointerId: 1, clientX: -60, currentTarget: { setPointerCapture: vi.fn() },
      });
      strip().props.onPointerUp({
        pointerId: 1, currentTarget: { hasPointerCapture: () => true, releasePointerCapture: vi.fn() },
      });
    });
    expect(view.root.findAllByProps({ "aria-label": "Next mapped place" })).toHaveLength(0);
    await act(async () => {
      strip().props.onPointerDown({ button: 0, pointerId: 2, clientX: 100 });
      strip().props.onPointerMove({
        pointerId: 2, clientX: 500, currentTarget: { setPointerCapture: vi.fn() },
      });
      strip().props.onPointerUp({
        pointerId: 2, currentTarget: { hasPointerCapture: () => true, releasePointerCapture: vi.fn() },
      });
    });
    expect(view.root.findAllByProps({ "aria-label": "Next mapped place" })).toHaveLength(1);
    await act(async () => view.unmount());
  });

  it("shows inline place cards and retains a preview after an unsuccessful selected lookup", async () => {
    vi.mocked(getOpenPlacePreview).mockResolvedValueOnce({
      description: "A verified landmark description.",
      photos: [{ imageUrl: "https://example.org/landmark.jpg", photoPageUrl: "https://example.org/source", photoCredit: "Photographer · CC BY-SA 4.0" }],
    });
    vi.mocked(getOpenPlaceDetails).mockResolvedValueOnce(null);
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => { view = TestRenderer.create(<CavemanMapLibreMap
      points={[{ label: "Paris · Eiffel Tower", latitude: 48.8584, longitude: 2.2945 }]} connectPoints={false} />); });
    const strip = view.root.findByProps({ "aria-label": "Inline mapped places" });
    expect(strip.findAllByType("img")[0]?.props.src).toBe("https://example.org/landmark.jpg");
    await act(async () => strip.findByProps({ "aria-label": "Show Paris · Eiffel Tower on map" }).props.onClick());
    expect(strip.findByProps({ "aria-pressed": true })).toBeDefined();
    const selected = view.root.findByProps({ "aria-label": "Selected place: Paris · Eiffel Tower" });
    expect(selected.findAllByType("img")[0]?.props.src).toBe("https://example.org/landmark.jpg");
    expect(selected.findAllByType("p").some(p => p.props.children === "A verified landmark description.")).toBe(true);
    await act(async () => view.unmount());
  });
  it("closes the map and opens POI websites in the session browser, never Chrome", async () => {
    vi.stubGlobal("document", {
      body: { style: { overflow: "auto" } },
      addEventListener: vi.fn(), removeEventListener: vi.fn(),
    });
    vi.mocked(getOpenPlaceDetails).mockResolvedValueOnce({
      websiteUrl: "https://example.org/park",
      description: "Park landmark",
    });
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => { view = TestRenderer.create(
      <CavemanBrowserContext.Provider value="sess-map">
        <CavemanMapLibreMap points={[{ label: "Example Park", latitude: 40.78, longitude: -73.96 }]}
          connectPoints={false} />
      </CavemanBrowserContext.Provider>,
    ); });
    await act(async () => view.root.findByProps({ "aria-label": "Expand map" }).props.onClick());
    await act(async () => view.root.findByProps({ "aria-label": "Mapped places" }).findByProps({ "aria-label": "Show Example Park on map" }).props.onClick());
    await act(async () => view.root.findByProps({ "aria-label": "Place details for Example Park" })
      .findAllByType("button").find((button) => button.props.children === "Website")?.props.onClick());
    expect(openUrlInSessionBrowser).toHaveBeenCalledWith("https://example.org/park", "sess-map");
    expect(view.root.findAllByProps({ "aria-label": "Expanded interactive map" })).toHaveLength(0);
    expect(openUrl).not.toHaveBeenCalled();
    await act(async () => view.unmount());
  });
  it("shows multiple place photos and changes the displayed credit with the selection", async () => {
    vi.stubGlobal("document", {
      body: { style: { overflow: "auto" } }, addEventListener: vi.fn(), removeEventListener: vi.fn(),
    });
    const photos = ["First", "Second"].map((name) => ({
      imageUrl: `https://upload.wikimedia.org/${name}.jpg`,
      photoPageUrl: `https://commons.wikimedia.org/wiki/File:${name}.jpg`,
      photoCredit: `${name} photographer · CC BY-SA 4.0`,
    }));
    vi.mocked(getOpenPlaceDetails).mockResolvedValueOnce({ ...photos[0], photos });
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => { view = TestRenderer.create(<CavemanMapLibreMap
      points={[{ label: "Photo Park", latitude: 40.78, longitude: -73.96 }]} connectPoints={false} />); });
    await act(async () => view.root.findByProps({ "aria-label": "Expand map" }).props.onClick());
    await act(async () => view.root.findByProps({ "aria-label": "Mapped places" }).findByProps({ "aria-label": "Show Photo Park on map" }).props.onClick());
    const gallery = () => view.root.findByProps({ "aria-label": "Photos of Photo Park" });
    expect(gallery().findByProps({ alt: "Photo Park — photo 1 of 2" }).props.src).toBe(photos[0]!.imageUrl);
    await act(async () => gallery().findByProps({ "aria-label": "Show photo 2 of 2" }).props.onClick());
    expect(gallery().findByProps({ alt: "Photo Park — photo 2 of 2" }).props.src).toBe(photos[1]!.imageUrl);
    expect(gallery().findByType("a").props.href).toBe(photos[1]!.photoPageUrl);
    expect(gallery().findByType("a").props.children).toBe(photos[1]!.photoCredit);
    await act(async () => gallery().findByProps({ "aria-label": "Expand photo 2 of 2 of Photo Park" }).props.onClick());
    expect(view.root.findByProps({ role: "dialog", "aria-label": "Photos of Photo Park" })).toBeDefined();
    expect(view.root.findByProps({ "aria-label": "Zoom in" })).toBeDefined();
    await act(async () => view.root.findByProps({ "aria-label": "Previous photo" }).props.onClick());
    expect(view.root.findByProps({ "aria-label": "Photos of Photo Park" }).findAllByType("img")
      .some((image) => image.props.alt === "Photo Park" && image.props.src === photos[0]!.imageUrl)).toBe(true);
    await act(async () => view.root.findByProps({ "aria-label": "Close photo viewer" }).props.onClick());
    expect(view.root.findAllByProps({ "aria-label": "Close photo viewer" })).toHaveLength(0);
    await act(async () => view.unmount());
  });

  it("replaces an old selected-place rate-limit with photos from a successful background preview", async () => {
    vi.stubGlobal("document", {
      body: { style: { overflow: "auto" } },
      addEventListener: vi.fn(), removeEventListener: vi.fn(),
    });
    let completePreview!: (result: { status: "ok"; description: string; photos: Array<{
      imageUrl: string; photoPageUrl: string; photoCredit: string;
    }> }) => void;
    vi.mocked(getOpenPlacePreview).mockImplementationOnce(() => new Promise((resolve) => {
      completePreview = resolve;
    }));
    vi.mocked(getOpenPlaceDetails).mockResolvedValueOnce({ status: "rate_limited" });
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      view = TestRenderer.create(<CavemanMapLibreMap
        points={[{ label: "Delayed Landmark", latitude: 40.78, longitude: -73.97 }]}
        connectPoints={false} />);
    });
    await act(async () => view.root.findByProps({ "aria-label": "Expand map" }).props.onClick());
    await act(async () => view.root.findByProps({ "aria-label": "Mapped places" })
      .findByProps({ "aria-label": "Show Delayed Landmark on map" }).props.onClick());
    const details = () => view.root.findByProps({ "aria-label": "Place details for Delayed Landmark" });
    expect(details().findAllByType("p").some((p) => String(p.props.children).includes("Photo service"))).toBe(false);
    await act(async () => {
      completePreview({ status: "ok", description: "Verified after cooldown", photos: [{
        imageUrl: "https://upload.wikimedia.org/retried.jpg",
        photoPageUrl: "https://commons.wikimedia.org/wiki/File:Retried.jpg",
        photoCredit: "Photographer · CC BY-SA 4.0",
      }] });
      await Promise.resolve();
    });
    expect(details().findAllByType("p").some((p) => p.props.children === "Verified after cooldown")).toBe(true);
    expect(details().findByProps({ "aria-label": "Photos of Delayed Landmark" })
      .findAllByType("img")[0]?.props.src).toBe("https://upload.wikimedia.org/retried.jpg");
    await act(async () => view.unmount());
  });

  it("opens a full-size map, closes on Escape, and restores body scrolling", async () => {
    const listeners = new Map<string, (event: { key: string }) => void>();
    const body = { style: { overflow: "auto" } };
    vi.stubGlobal("document", {
      body,
      addEventListener: (name: string, listener: (event: { key: string }) => void) => listeners.set(name, listener),
      removeEventListener: (name: string) => listeners.delete(name),
    });
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      view = TestRenderer.create(<CavemanMapLibreMap
        points={[{ label: "Central Park", latitude: 40.78, longitude: -73.96 }]}
        connectPoints={false}
      />);
    });
    expect(view.root.findAllByProps({ "aria-label": "Expand map" })).toHaveLength(1);
    expect(view.root.findAllByProps({ role: "dialog" })).toHaveLength(0);
    await act(async () => {
      view.root.findByProps({ "aria-label": "Expand map" }).props.onClick();
    });
    expect(view.root.findAllByProps({ role: "dialog" })).toHaveLength(1);
    expect(view.root.findAllByProps({ "aria-label": "Interactive map with named location markers" })).toHaveLength(2);
    expect(body.style.overflow).toBe("hidden");
    await act(async () => {
      listeners.get("keydown")?.({ key: "Escape" });
    });
    expect(view.root.findAllByProps({ role: "dialog" })).toHaveLength(0);
    expect(body.style.overflow).toBe("auto");
    await act(async () => {
      view.root.findByProps({ "aria-label": "Expand map" }).props.onClick();
    });
    await act(async () => {
      view.root.findByProps({ "aria-label": "Close expanded map" }).props.onClick();
    });
    expect(view.root.findAllByProps({ role: "dialog" })).toHaveLength(0);
    await act(async () => view.unmount());
  });
  it("lists supplied place details without inventing metadata for other places", async () => {
    vi.stubGlobal("document", {
      body: { style: { overflow: "auto" } },
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    });
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      view = TestRenderer.create(<CavemanMapLibreMap
        points={[
          { label: "Harlem Meer", latitude: 40.796, longitude: -73.951, category: "Nature preserve", rating: 4.5, websiteUrl: "https://example.com/meer" },
          { label: "Belvedere Castle", latitude: 40.779, longitude: -73.969 },
        ]}
        connectPoints={true}
      />);
    });
    await act(async () => view.root.findByProps({ "aria-label": "Expand map" }).props.onClick());
    expect(view.root.findByProps({ "aria-label": "Mapped places" })).toBeDefined();
    expect(view.root.findByProps({ "aria-label": "Mapped places" }).findAllByType("a")).toHaveLength(1);
    expect(view.root.findByProps({ "aria-label": "Mapped places" }).findAllByType("a")[0]?.props.href).toBe("https://example.com/meer");
    await act(async () => view.root.findByProps({ "aria-label": "Mapped places" }).findByProps({ "aria-label": "Show Belvedere Castle on map" }).props.onClick());
    expect(view.root.findByProps({ "aria-label": "Place details for Belvedere Castle" })).toBeDefined();
    expect(view.root.findByProps({ "aria-label": "Mapped places" }).findAllByProps({ "aria-label": "Show Belvedere Castle on map" })).toHaveLength(0);
    expect(getOpenPlaceDetails).toHaveBeenCalledTimes(1);
    expect(getOpenPlaceDetails).toHaveBeenCalledWith(expect.objectContaining({ label: "Belvedere Castle" }));
    // A single rate-limited worker starts the first POI before the next one;
    // loading the remaining preview is intentionally paced.
    expect(getOpenPlacePreview).toHaveBeenCalledTimes(1);
    expect(view.root.findByProps({ "aria-label": "Place details for Belvedere Castle" })
      .findAllByType("button").some((button) => button.props.children === "Directions" ||
        button.props.children === "Source: OpenStreetMap" ||
        button.props.children?.[0] === "OpenStreetMap")).toBe(false);
    expect(openUrl).not.toHaveBeenCalled();
    await act(async () => view.root.findByProps({ "aria-label": "Place details for Belvedere Castle" })
      .findAllByType("button")[0]?.props.onClick());
    expect(view.root.findByProps({ "aria-label": "Mapped places" }).findAllByProps({ "aria-label": "Show Belvedere Castle on map" })).toHaveLength(1);
    await act(async () => view.unmount());
  });

  it("preserves markers, connections and attribution when globe initialization fails and tiles emit recoverable errors", async () => {
    let resolveVerifiedPreview!: (value: OpenPlaceDetails | null) => void;
    vi.mocked(getOpenPlacePreview).mockImplementationOnce(() =>
      new Promise<OpenPlaceDetails | null>((resolve) => { resolveVerifiedPreview = resolve; }));
    const source = { version: 8, sources: {}, layers: [] };
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue({ ok: true, json: async () => source }));
    let attributionReady = false;
    const attribution = {
      removeAttribute: vi.fn(),
      classList: {
        remove: vi.fn(),
        contains: vi.fn((name: string) => name === "maplibregl-compact" ||
          (name === "maplibregl-attrib-empty" && !attributionReady)),
      },
    };
    const container = { querySelector: vi.fn().mockReturnValue(attribution) };
    const callbacks = new Map<string, (event?: { error: Error }) => void>();
    const markerButtons: Array<{ handlers: Record<string, () => void> }> = [];
    const marker = { setLngLat: vi.fn(), setPopup: vi.fn(), addTo: vi.fn() };
    marker.setLngLat.mockReturnValue(marker);
    marker.setPopup.mockReturnValue(marker);
    vi.mocked(Marker).mockImplementation(function () { return marker as unknown as Marker; });
    vi.mocked(LngLatBounds).mockImplementation(function () { return { extend: vi.fn() } as unknown as LngLatBounds; });
    const lineSource = { setData: vi.fn() };
    const map = {
      on: vi.fn((event: string, handler: (event?: { error: Error }) => void) => callbacks.set(event, handler)),
      once: vi.fn((event: string, handler: (event?: { error: Error }) => void) => callbacks.set(event, handler)),
      off: vi.fn((event: string) => callbacks.delete(event)),
      getContainer: vi.fn(() => container),
      setProjection: vi.fn(() => { throw new Error("Globe unavailable"); }),
      addControl: vi.fn(),
      fitBounds: vi.fn(),
      getZoom: vi.fn(() => 12),
      flyTo: vi.fn(),
      addSource: vi.fn(),
      addLayer: vi.fn(),
      getSource: vi.fn(() => lineSource),
      remove: vi.fn(),
    };
    vi.mocked(MapLibreMap).mockImplementation(function () { return map as unknown as MapLibreMap; });
    vi.stubGlobal("document", {
      body: { style: { overflow: "auto" } },
      createElement: vi.fn(() => {
        const button = {
          handlers: {} as Record<string, () => void>,
          addEventListener(event: string, callback: () => void) { button.handlers[event] = callback; },
          setAttribute: vi.fn(), className: "", textContent: "", title: "", type: "",
        };
        markerButtons.push(button);
        return button;
      }),
      addEventListener: vi.fn(), removeEventListener: vi.fn(),
    });
    const warnings = vi.spyOn(console, "warn").mockImplementation(() => {});
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      view = TestRenderer.create(<CavemanMapLibreMap
        points={[
          { label: "First", latitude: 40.78, longitude: -73.96 },
          { label: "Second", latitude: 40.79, longitude: -73.95 },
        ]}
        connectPoints
      />, {
        createNodeMock: (element) => element.props["aria-label"] === "Interactive map with named location markers"
          ? container : null,
      });
    });
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    expect(Marker).toHaveBeenCalledTimes(2);
    expect(map.fitBounds).toHaveBeenCalledWith(expect.anything(), expect.objectContaining({
      padding: { top: 45, right: 45, bottom: 140, left: 45 },
    }));
    expect(marker.setPopup).not.toHaveBeenCalled();
    await act(async () => markerButtons[0]?.handlers.click?.());
    expect(view.root.findByProps({ "aria-label": "Inline mapped places" })
      .findByProps({ "aria-label": "Show First on map" }).props["aria-pressed"]).toBe(true);
    await act(async () => view.root.findByProps({ "aria-label": "Inline mapped places" })
      .findByProps({ "aria-label": "Show Second on map" }).props.onClick());
    expect(map.flyTo).toHaveBeenCalledWith(expect.objectContaining({ center: [-73.95, 40.79] }));
    await act(async () => markerButtons[0]?.handlers.click?.());
    expect(view.root.findByProps({ "aria-label": "Selected place: First" })).toBeDefined();
    expect(view.root.findAllByProps({ "aria-label": "Close selected place" })).toHaveLength(1);
    expect(map.flyTo).toHaveBeenCalled();
    await act(async () => view.root.findByProps({ "aria-label": "Close selected place" }).props.onClick());
    expect(view.root.findAllByProps({ "aria-label": "Selected place: First" })).toHaveLength(0);
    await act(async () => markerButtons[0]?.handlers.click?.());
    await act(async () => view.root.findByProps({ "aria-label": "Selected place: First" })
      .findAllByType("button").find((button) => button.props.children === "View details")?.props.onClick());
    expect(view.root.findAllByProps({ role: "dialog" })).toHaveLength(1);
    expect(view.root.findByProps({ "aria-label": "Place details for First" })).toBeDefined();
    expect(vi.mocked(MapLibreMap).mock.calls[0]?.[0]).toMatchObject({ renderWorldCopies: false, attributionControl: false });
    expect(AttributionControl).toHaveBeenCalledWith({ compact: true });
    expect(attribution.removeAttribute).not.toHaveBeenCalled();
    // Source attribution is initially empty; the panel must still close when
    // the provider's real credit arrives asynchronously.
    attributionReady = true;
    await act(async () => callbacks.get("sourcedata")?.());
    expect(attribution.removeAttribute).toHaveBeenCalledWith("open");
    expect(attribution.classList.remove).toHaveBeenCalledWith("maplibregl-compact-show");
    expect(callbacks.has("sourcedata")).toBe(false);
    expect(callbacks.has("styledata")).toBe(false);

    await act(async () => callbacks.get("style.load")?.());
    expect(map.addSource).toHaveBeenCalledWith("caveman-point-connection", expect.objectContaining({ type: "geojson" }));
    expect(map.addLayer).toHaveBeenCalledWith(expect.objectContaining({ id: "caveman-point-connection-line" }));
    expect(map.setProjection).toHaveBeenCalledWith({ type: "globe" });
    expect(warnings).toHaveBeenCalledWith(expect.stringContaining("Globe projection unavailable"), expect.any(Error));

    // Wikimedia verification finishes after the map and route were drawn.
    // Update the existing marker/source in place without replacing MapLibre.
    await act(async () => {
      resolveVerifiedPreview({
        description: "Verified first place",
        verifiedLocation: {
          latitude: 40.7805, longitude: -73.959, wikidataId: "Q12345", source: "Wikidata",
        },
      });
      await Promise.resolve();
    });
    expect(marker.setLngLat).toHaveBeenCalledWith([-73.959, 40.7805]);
    expect(lineSource.setData).toHaveBeenCalledWith(expect.objectContaining({
      geometry: { type: "LineString", coordinates: [
        [-73.959, 40.7805], [-73.95, 40.79],
      ] },
    }));
    expect(MapLibreMap).toHaveBeenCalledTimes(2);
    expect(view.root.findByProps({ "aria-label": "Place details for First" })
      .findAllByType("p").some(p => String(p.props.children).includes("Map marker adjusted"))).toBe(true);

    await act(async () => callbacks.get("error")?.({ error: new Error("Optional tile request failed") }));
    expect(view.root.findAllByProps({ role: "status" })).toHaveLength(0);
    expect(warnings).toHaveBeenCalledWith(expect.stringContaining("MapLibre resource error"), expect.any(Error));
    await act(async () => view.unmount());
    expect(map.remove).toHaveBeenCalledTimes(2);
    warnings.mockRestore();
  });
});
