import type { ExpressionSpecification, StyleSpecification, SymbolLayerSpecification } from "maplibre-gl";

/** A Code Dweller cartographic theme, not another OpenFreeMap preset. The
 * provider remains responsible for vector data, sprites, glyphs and attribution.
 * Never replace a user-configured style with this palette. */
const DARK_PAINT: Record<string, Record<string, string | number>> = {
  background: { "background-color": "#252d3b" },
  water: { "fill-color": "#13233b" },
  landcover_ice_shelf: { "fill-color": "#44536c" },
  landuse_residential: { "fill-color": "#303848" },
  landcover_wood: { "fill-color": "#304b43", "fill-opacity": 0.9 },
  park: { "fill-color": "#365b49", "fill-opacity": 1 },
  park_outline: { "line-color": "#466c55", "line-opacity": 0.75 },
  waterway: { "line-color": "#1d4065" },
  building: { "fill-color": "#41495a", "fill-opacity": 0.85 },
  highway_path: { "line-color": "#52645e" },
  highway_minor: { "line-color": "#566176" },
  highway_major_casing: { "line-color": "#26364c" },
  highway_major_inner: { "line-color": "#748095" },
  highway_major_subtle: { "line-color": "#596a80" },
  highway_motorway_casing: { "line-color": "#253447" },
  highway_motorway_inner: { "line-color": "#96958a" },
  highway_motorway_subtle: { "line-color": "#5c6f85" },
  highway_name_other: { "text-color": "#e0e5ed", "text-halo-color": "#252d3b", "text-halo-width": 1.7 },
  highway_ref: { "text-color": "#e4ebf4", "text-halo-color": "#24364f" },
  water_name: { "text-color": "#82a9d0", "text-halo-color": "#13233b" },
  place_other: { "text-color": "#c9bedb", "text-halo-color": "#252d3b", "text-opacity": 0.95, "text-halo-width": 2 },
  place_suburb: { "text-color": "#c9bedb", "text-halo-color": "#252d3b", "text-halo-width": 2 },
  place_village: { "text-color": "#90a0b2", "text-halo-color": "#263348" },
  place_town: { "text-color": "#a1b0c1", "text-halo-color": "#263348" },
  place_city: { "text-color": "#acb9c9", "text-halo-color": "#263348" },
  place_city_large: { "text-color": "#b7c4d3", "text-halo-color": "#263348" },
  place_state: { "text-color": "#adbfd4", "text-halo-color": "#263348", "text-halo-width": 1.5 },
  place_country_other: { "text-color": "#bbc9dc", "text-halo-color": "#263348", "text-halo-width": 1.5 },
  place_country_minor: { "text-color": "#cad7e7", "text-halo-color": "#263348", "text-halo-width": 1.5 },
  place_country_major: { "text-color": "#dce5f1", "text-halo-color": "#263348", "text-halo-width": 1.6 },
  place_continent: { "text-color": "#ebf0f7", "text-halo-color": "#263348", "text-halo-width": 1.8 },
  railway: { "line-color": "#3d506b" },
  railway_dashline: { "line-color": "#8badd4" },
  railway_transit: { "line-color": "#344862" },
  railway_transit_dashline: { "line-color": "#7296c3" },
  "aeroway-runway": { "line-color": "#6b7b9d" },
  "aeroway-runway-casing": { "line-color": "#354761" },
  "aeroway-taxiway": { "line-color": "#526886" },
  "aeroway-area": { "fill-color": "#36465f" },
};

// Preserve orientation labels while letting the selected destinations lead.
const LABEL_LAYOUT: Record<string, Record<string, unknown>> = {
  highway_name_other: { "text-size": ["interpolate", ["linear"], ["zoom"], 11, 11, 15, 12, 19, 14], "text-transform": "none" },
  place_other: { "text-size": ["interpolate", ["linear"], ["zoom"], 11, 11, 14, 13, 17, 15], "text-letter-spacing": 0.08 },
  place_suburb: { "text-size": ["interpolate", ["linear"], ["zoom"], 9, 11, 13, 13, 16, 15], "text-letter-spacing": 0.08 },
  place_village: { "text-size": ["interpolate", ["linear"], ["zoom"], 8, 9, 12, 10, 15, 12] },
  place_town: { "text-size": ["interpolate", ["linear"], ["zoom"], 6, 10, 11, 12, 14, 13] },
  place_city: { "text-size": ["interpolate", ["linear"], ["zoom"], 4, 10, 9, 11, 13, 13] },
  place_city_large: { "text-size": ["interpolate", ["linear"], ["zoom"], 3, 11, 7, 13, 12, 15] },
  place_state: { "text-size": ["interpolate", ["linear"], ["zoom"], 2, 11, 5, 13, 9, 15] },
  place_country_other: { "text-size": ["interpolate", ["linear"], ["zoom"], 0, 11, 4, 13, 6, 15] },
  place_country_minor: { "text-size": ["interpolate", ["linear"], ["zoom"], 0, 11, 4, 14, 6, 16] },
  place_country_major: { "text-size": ["interpolate", ["linear"], ["zoom"], 0, 12, 3, 16, 5, 18] },
  place_continent: { "text-size": ["interpolate", ["linear"], ["zoom"], 0, 13, 3, 18, 5, 20] },
};

const PLACE_NAME: ExpressionSpecification = ["coalesce", ["get", "name:en"], ["get", "name_en"], ["get", "name:latin"], ["get", "name"]];
const TRANSIT_LAYOUT: NonNullable<SymbolLayerSpecification["layout"]> = {
  "text-field": PLACE_NAME, "text-font": ["Noto Sans Regular"], "text-size": 12,
  "text-anchor": "top", "text-offset": [0, 0.8], "text-max-width": 12,
  "icon-size": 0.85, "icon-optional": true, "text-optional": true,
  "symbol-sort-key": ["coalesce", ["get", "rank"], 100],
};
const TRANSIT_PAINT = { "text-color": "#95c3ff", "text-halo-color": "#1b2230", "text-halo-width": 1.8 };
const CONTEXT_LABELS: SymbolLayerSpecification[] = [
  {
    id: "cd-rail-stations", type: "symbol", source: "openmaptiles", "source-layer": "poi", minzoom: 12,
    filter: ["all", ["==", ["get", "class"], "railway"], ["match", ["get", "subclass"], ["station", "halt"], true, false]],
    layout: { ...TRANSIT_LAYOUT, "icon-image": "railway" }, paint: TRANSIT_PAINT,
  },
  {
    id: "cd-metro-stations", type: "symbol", source: "openmaptiles", "source-layer": "poi", minzoom: 14,
    filter: ["all", ["==", ["get", "class"], "railway"], ["match", ["get", "subclass"], ["subway", "tram_stop"], true, false]],
    layout: { ...TRANSIT_LAYOUT, "icon-image": "railway_metro" }, paint: TRANSIT_PAINT,
  },
  {
    id: "cd-airports", type: "symbol", source: "openmaptiles", "source-layer": "aerodrome_label", minzoom: 8,
    filter: ["has", "iata"],
    layout: { ...TRANSIT_LAYOUT, "icon-image": "airport", "text-size": 13,
      "text-field": ["step", ["zoom"], ["get", "iata"], 10, ["concat", PLACE_NAME, " (", ["get", "iata"], ")"]] },
    paint: TRANSIT_PAINT,
  },
];

export function themedCavemanMapStyle(base: StyleSpecification): StyleSpecification {
  const layers = base.layers.map((layer) => {
    const overrides = DARK_PAINT[layer.id];
    const layout = LABEL_LAYOUT[layer.id];
    if (!overrides && !layout) return layer;
    return {
      ...layer,
      ...(overrides ? { paint: { ...layer.paint, ...overrides } } : {}),
      ...(layout ? { layout: { ...layer.layout, ...layout } } : {}),
      ...(["place_other", "place_suburb"].includes(layer.id) ? { maxzoom: 20 } : {}),
      ...(layer.id === "place_other" ? { filter: ["all",
        ["match", ["geometry-type"], ["Point", "MultiPoint"], true, false],
        ["match", ["get", "class"], ["hamlet", "isolated_dwelling", "neighbourhood", "quarter"], true, false]] } : {}),
      ...(layer.id === "landuse_residential" ? { filter: ["==", ["get", "class"], "residential"] } : {}),
    };
  }) as StyleSpecification["layers"];
  if (base.sources.openmaptiles?.type === "vector") {
    const buildings = layers.findIndex(layer => layer.id === "building" || layer.type === "symbol");
    layers.splice(buildings < 0 ? layers.length : buildings, 0, {
      id: "cd-landuse-areas", type: "fill", source: "openmaptiles", "source-layer": "landuse", minzoom: 10,
      filter: ["match", ["get", "class"], ["commercial", "retail", "industrial", "hospital", "school", "university", "railway"], true, false],
      paint: { "fill-opacity": 0.55, "fill-color": ["match", ["get", "class"],
        ["commercial", "retail"], "#493c50", ["hospital", "school", "university"], "#41415e", "#3b414c"] },
    });
    layers.push(...CONTEXT_LABELS);
  }
  return { ...base, layers };
}
