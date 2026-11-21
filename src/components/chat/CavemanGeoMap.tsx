import { lazy, Suspense } from "react";
import { defineComponent } from "@openuidev/react-lang";
import { z } from "zod/v4";
import type { CavemanMapPoint } from "./CavemanMapLibreMap";

// Importing the map implementation only when a response actually contains a map keeps
// MapLibre, its worker and its CSS out of the normal chat initialization path.
const MapLibreMap = lazy(() => import("./CavemanMapLibreMap"));

export function cavemanMapPoints(
  labels: string[], latitudes: number[], longitudes: number[],
  details?: Array<{ category?: string; rating?: number; imageUrl?: string; websiteUrl?: string }>,
): CavemanMapPoint[] | undefined {
  if (!labels.length || labels.length > 25 || labels.length !== latitudes.length || labels.length !== longitudes.length) {
    return undefined;
  }
  if (details && details.length !== labels.length) return undefined;
  const points = labels.map((label, index) => ({
    label: label.trim(),
    latitude: latitudes[index]!,
    longitude: longitudes[index]!,
    ...details?.[index],
  }));
  return points.every(point => point.label.length > 0 && point.label.length <= 100
    && Number.isFinite(point.latitude) && Math.abs(point.latitude) <= 85.05112878
    && Number.isFinite(point.longitude) && Math.abs(point.longitude) <= 180)
    ? points : undefined;
}

export const GeoMap = defineComponent({
  name: "GeoMap",
  description: "Interactive map of 1–25 geographic locations. Supply matching arrays of place labels, latitudes, and longitudes. Optional connectPoints draws straight lines, NOT pedestrian/road directions. Optional details array (same length) can include categories, ratings, images, and website URLs. Named place cards, click-to-focus, zoom and globe view are provided by the map. Map tiles require internet.",
  props: z.object({
    title: z.string().min(1).max(160),
    labels: z.array(z.string().min(1).max(100)).min(1).max(25),
    latitudes: z.array(z.number().finite().min(-85.05112878).max(85.05112878)).min(1).max(25),
    longitudes: z.array(z.number().finite().min(-180).max(180)).min(1).max(25),
    connectPoints: z.boolean().optional(),
    details: z.array(z.object({
      category: z.string().min(1).max(80).optional(),
      rating: z.number().finite().min(0).max(5).optional(),
      imageUrl: z.url().startsWith("https://").optional(),
      websiteUrl: z.url().startsWith("https://").optional(),
    })).min(1).max(25).optional(),
  }),
  component: ({ props }) => {
    const points = cavemanMapPoints(props.labels, props.latitudes, props.longitudes, props.details);
    // Invalid generated arguments are a model/schema diagnostic, not a user-
    // facing chat warning. Other valid parts of the answer still render.
    if (!points) return null;
    return (
      <section className="min-w-0" data-caveman-geo-map>
        <h4 className="mb-2 text-subhead font-semibold text-[var(--text-primary)]">{props.title}</h4>
        <Suspense fallback={<div className="h-80 rounded-panel border border-[var(--glass-border)] p-3 text-ui text-[var(--text-secondary)]">Loading interactive map…</div>}>
          <MapLibreMap points={points} connectPoints={props.connectPoints === true} />
        </Suspense>
      </section>
    );
  },
});
