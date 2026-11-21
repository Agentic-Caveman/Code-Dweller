import { describe, expect, it } from "vitest";
import type { StyleSpecification, SymbolLayerSpecification } from "maplibre-gl";
import { createExpression, featureFilter, validateStyleMin } from "@maplibre/maplibre-gl-style-spec";
import { themedCavemanMapStyle } from "./CavemanMapStyle";

describe("Code Dweller custom map palette", () => {
  it("adds named transit and airport layers from the existing vector source", () => {
    const base: StyleSpecification = { version: 8,
      glyphs: "https://tiles.openfreemap.org/fonts/{fontstack}/{range}.pbf",
      sprite: "https://tiles.openfreemap.org/sprites/ofm_f384/ofm", sources: {
      openmaptiles: { type: "vector", url: "https://tiles.openfreemap.org/planet" },
    }, layers: [{ id: "background", type: "background" },
      { id: "building", type: "fill", source: "openmaptiles", "source-layer": "building" },
      { id: "place_suburb", type: "symbol", source: "openmaptiles", "source-layer": "place", maxzoom: 15 },
      { id: "place_other", type: "symbol", source: "openmaptiles", "source-layer": "place", maxzoom: 14 },
    ] };
    const style = themedCavemanMapStyle(base);
    expect(validateStyleMin(style)).toEqual([]);
    expect(style.sources).toEqual(base.sources);
    expect(style.layers.find(l => l.id === "cd-rail-stations")).toMatchObject({
      type: "symbol", source: "openmaptiles", "source-layer": "poi", minzoom: 12,
      layout: { "icon-image": "railway", "text-optional": true },
    });
    expect(style.layers.find(l => l.id === "cd-metro-stations")).toMatchObject({
      "source-layer": "poi", minzoom: 14, layout: { "icon-image": "railway_metro" },
    });
    expect(style.layers.find(l => l.id === "cd-airports")).toMatchObject({
      "source-layer": "aerodrome_label", minzoom: 8, layout: { "icon-image": "airport" },
    });
    const accepts = (id: string, properties: Record<string, string>) => featureFilter(
      (style.layers.find(l => l.id === id) as SymbolLayerSpecification).filter, `layers.${id}.filter`,
    ).filter({ zoom: 14 }, { type: 1, properties });
    expect(accepts("cd-rail-stations", { class: "railway", subclass: "station" })).toBe(true);
    expect(accepts("cd-rail-stations", { class: "railway", subclass: "halt" })).toBe(true);
    expect(accepts("cd-rail-stations", { class: "railway", subclass: "subway" })).toBe(false);
    expect(accepts("cd-metro-stations", { class: "railway", subclass: "subway" })).toBe(true);
    expect(accepts("cd-metro-stations", { class: "restaurant", subclass: "cafe" })).toBe(false);
    expect(accepts("cd-airports", { iata: "CDG" })).toBe(true);
    expect(accepts("cd-airports", {})).toBe(false);
    expect(accepts("place_other", { class: "quarter" })).toBe(true);
    expect(accepts("place_other", { class: "neighbourhood" })).toBe(true);
    expect(accepts("place_other", { class: "restaurant" })).toBe(false);
    const airport = style.layers.find(l => l.id === "cd-airports") as SymbolLayerSpecification;
    const text = createExpression(airport.layout?.["text-field"], "layers.cd-airports.layout.text-field");
    expect(text.result).toBe("success");
    if (text.result !== "success") throw new Error("Invalid airport text expression");
    const feature = { type: 1 as const, properties: { iata: "CDG", name: "Charles de Gaulle" } };
    expect(text.value.evaluate({ zoom: 9 }, feature)).toBe("CDG");
    expect(text.value.evaluate({ zoom: 11 }, feature)).toBe("Charles de Gaulle (CDG)");
    expect(style.layers.find(l => l.id === "place_suburb")?.maxzoom).toBe(20);
    expect(style.layers.findIndex(l => l.id === "cd-landuse-areas")).toBeLessThan(style.layers.findIndex(l => l.id === "building"));
    expect(base.layers).toHaveLength(4);
  });
  it("keeps the tile source and attribution while applying readable road, park and water colors", () => {
    const base = {
      version: 8,
      sources: { places: { type: "vector", url: "https://tiles.openfreemap.org/planet", attribution: "© OpenMapTiles" } },
      layers: [
        { id: "background", type: "background", paint: { "background-color": "#45516E" } },
        { id: "water", type: "fill", source: "places", "source-layer": "water", paint: { "fill-color": "#38435C" } },
        { id: "park", type: "fill", source: "places", "source-layer": "landuse", paint: { "fill-color": "#45516E" } },
        { id: "highway_minor", type: "line", source: "places", "source-layer": "transportation", paint: { "line-color": "#334" } },
        { id: "place_city", type: "symbol", source: "places", "source-layer": "place", layout: { "text-size": 10 }, paint: { "text-color": "#aaa" } },
        { id: "place_country_major", type: "symbol", source: "places", "source-layer": "place", layout: { "text-size": 10 }, paint: { "text-color": "#aaa" } },
        { id: "custom", type: "line", source: "places", "source-layer": "transportation", paint: { "line-color": "#fff" } },
      ],
    } as StyleSpecification;
    const themed = themedCavemanMapStyle(base);
    expect(themed.sources).toEqual(base.sources);
    expect(themed.layers.find((layer) => layer.id === "water")?.paint).toHaveProperty("fill-color", "#13233b");
    expect(themed.layers.find((layer) => layer.id === "park")?.paint).toHaveProperty("fill-color", "#365b49");
    expect(themed.layers.find((layer) => layer.id === "highway_minor")?.paint).toHaveProperty("line-color", "#566176");
    expect(themed.layers.find((layer) => layer.id === "place_city")?.layout?.["text-size"]).toEqual(
      ["interpolate", ["linear"], ["zoom"], 4, 10, 9, 11, 13, 13]);
    expect(themed.layers.find((layer) => layer.id === "place_country_major")?.paint).toHaveProperty("text-color", "#dce5f1");
    expect(themed.layers.find((layer) => layer.id === "custom")).toEqual(base.layers[6]);
    expect(base.layers[4]?.layout).toHaveProperty("text-size", 10);
    expect(base.layers[0]?.paint).toHaveProperty("background-color", "#45516E");
  });
});
