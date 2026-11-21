import { useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ArrowLeft, ChevronLeft, ChevronRight, ExternalLink, MapPin, Maximize2, X } from "lucide-react";
import { AttributionControl, GlobeControl, LngLatBounds, Map, Marker, NavigationControl, setWorkerUrl, type GeoJSONSource, type StyleSpecification } from "maplibre-gl";
import workerUrl from "maplibre-gl/dist/maplibre-gl-worker.mjs?worker&url";
import "maplibre-gl/dist/maplibre-gl.css";
import { themedCavemanMapStyle } from "./CavemanMapStyle";
import { getCachedOpenPlacePreview, getOpenPlaceDetails, getOpenPlacePreview, verifiedMapLocation, type OpenPlaceDetails, type OpenPlacePhoto } from "../../lib/cavemanPlaceData";
import { loadMapPlacePreviews } from "../../lib/cavemanPlacePreviewQueue";
import { placeCardFields } from "./CavemanPlacePopup";
import { SharedImageViewer } from "./SharedImageViewer";
import { CavemanBrowserContext } from "./CavemanBrowserContext";
import { openUrlInSessionBrowser } from "../../lib/openSessionBrowserUrl";

export type CavemanMapPoint = {
  label: string;
  latitude: number;
  longitude: number;
  category?: string;
  rating?: number;
  imageUrl?: string;
  websiteUrl?: string;
};

// Switch providers here (or set the Vite build variable) without changing AI
// responses or the MapLibre component. The library and worker remain local.
const OVERRIDE_STYLE_URL = import.meta.env.VITE_CODE_DWELLER_MAP_STYLE_URL?.trim();
const MAP_STYLE_URL = OVERRIDE_STYLE_URL || "https://tiles.openfreemap.org/styles/fiord";

setWorkerUrl(workerUrl);

type MapData = { points: CavemanMapPoint[]; connectPoints: boolean };

function MapCanvas({ mapData, correctedPoints, expanded = false, selectedIndex, onSelectPoint, onViewDetails, placeDetails }: {
  mapData: MapData;
  correctedPoints: CavemanMapPoint[];
  expanded?: boolean;
  selectedIndex: number | null;
  onSelectPoint: (index: number | null) => void;
  onViewDetails: (index: number) => void;
  placeDetails: Record<number, OpenPlaceDetails | null>;
}) {
  const containerRef = useRef<HTMLDivElement>(null);
  const mapRef = useRef<Map | null>(null);
  const markersRef = useRef<HTMLButtonElement[]>([]);
  const mapMarkersRef = useRef<Marker[]>([]);
  // Keep the original map instance and style: verified coordinates can arrive
  // one by one as native previews finish.
  const correctedPointsRef = useRef(correctedPoints);
  correctedPointsRef.current = correctedPoints;
  const [error, setError] = useState<string | null>(null);
  const selectedPoint = selectedIndex !== null ? mapData.points[selectedIndex] : undefined;
  const selectedDetails = selectedPoint ? placeCardFields(selectedPoint, placeDetails[selectedIndex!]) : undefined;
  useEffect(() => {
    markersRef.current.forEach((marker, index) => marker.setAttribute("aria-pressed", String(index === selectedIndex)));
    const point = selectedIndex !== null ? correctedPoints[selectedIndex] : undefined;
    if (point && mapRef.current) {
      mapRef.current.flyTo({ center: [point.longitude, point.latitude], zoom: Math.max(mapRef.current.getZoom(), 15.2), padding: expanded ? 45 : { top: 45, right: 45, bottom: 140, left: 45 }, duration: 500 });
    }
  }, [selectedIndex, correctedPoints, expanded]);

  useEffect(() => {
    const map = mapRef.current;
    if (!map) return;
    mapMarkersRef.current.forEach((marker, index) => {
      const point = correctedPoints[index];
      if (point) marker.setLngLat([point.longitude, point.latitude]);
    });
    const source = map.getSource?.("caveman-point-connection") as GeoJSONSource | undefined;
    if (source && mapData.connectPoints) source.setData({
      type: "Feature",
      geometry: { type: "LineString",
        coordinates: correctedPoints.map(point => [point.longitude, point.latitude]) },
      properties: {},
    });
  }, [correctedPoints, mapData.connectPoints]);
  useEffect(() => {
    if (!containerRef.current || !mapData.points.length) return;
    setError(null);
    let activeMap: Map | undefined;
    let resizeObserver: ResizeObserver | undefined;
    let cancelled = false;
    void (async () => {
      try {
        // Apply the cartographic palette before MapLibre paints any tiles,
        // rather than flashing Fiord and repainting layer-by-layer afterward.
        const response = await fetch(MAP_STYLE_URL);
        if (!response.ok) throw new Error("Map style unavailable");
        const baseStyle = await response.json() as StyleSpecification;
        if (cancelled || !containerRef.current) return;
        // Previews may have resolved while the map style was loading.
        const locations = correctedPointsRef.current;
        const map = new Map({
          container: containerRef.current,
          style: OVERRIDE_STYLE_URL ? baseStyle : themedCavemanMapStyle(baseStyle),
          center: [locations[0]!.longitude, locations[0]!.latitude],
          zoom: 12,
          renderWorldCopies: false,
          attributionControl: false,
        });
        activeMap = map;
        mapRef.current = map;
        if (typeof ResizeObserver !== "undefined") {
          resizeObserver = new ResizeObserver(() => map.resize());
          resizeObserver.observe(containerRef.current);
        }

        // Individual sprite/glyph/tile errors are recoverable. A visible map
        // must not be branded as unavailable because one resource failed.
        map.on("error", (event) => {
          if (!cancelled) console.warn("[Caveman map] MapLibre resource error:", event.error);
        });

        // Establish the primary map content BEFORE optional globe controls.
        // A projection/control failure must never remove every place marker.
        for (const [index, location] of locations.entries()) {
          const markerButton = document.createElement("button");
          markerButton.type = "button";
          markerButton.className = "cd-map-place-marker";
          markerButton.textContent = location.rating !== undefined
            ? `★ ${location.rating.toFixed(1)}`
            : String(index + 1);
          markerButton.title = location.label;
          markerButton.setAttribute("aria-label", `Show ${location.label}`);
          markerButton.setAttribute("aria-pressed", String(index === selectedIndex));
          markersRef.current.push(markerButton);
          const mapMarker = new Marker({ element: markerButton, anchor: "bottom" });
          mapMarker.setLngLat([location.longitude, location.latitude]).addTo(map);
          mapMarkersRef.current.push(mapMarker);
          markerButton.addEventListener("click", () => {
            onSelectPoint(index);
          });
        }
        if (locations.length > 1) {
          const bounds = new LngLatBounds();
          for (const location of locations) bounds.extend([location.longitude, location.latitude]);
          map.fitBounds(bounds, { padding: expanded ? 45 : { top: 45, right: 45, bottom: 140, left: 45 }, maxZoom: 14, duration: 0 });
        }
        if (selectedIndex !== null && locations[selectedIndex]) {
          const selected = locations[selectedIndex];
          map.flyTo({ center: [selected.longitude, selected.latitude], zoom: 15.2, padding: expanded ? 45 : { top: 45, right: 45, bottom: 140, left: 45 }, duration: 0 });
        }

        // The original route overlay is independent of globe support and
        // must survive a failure to switch projections.
        // `style.load` arrives before every visible tile finishes. A failed
        // glyph/sprite/tile request should not prevent place connections from
        // being installed on an otherwise usable basemap.
        map.once("style.load", () => {
          if (cancelled) return;
          if (mapData.connectPoints && locations.length > 1) {
            try {
              map.addSource("caveman-point-connection", {
                type: "geojson",
                data: {
                  type: "Feature",
                  geometry: {
                    type: "LineString",
                    coordinates: correctedPointsRef.current.map(location => [location.longitude, location.latitude]),
                  },
                  properties: {},
                },
              });
              map.addLayer({
                id: "caveman-point-connection-line",
                type: "line",
                source: "caveman-point-connection",
                paint: { "line-color": "#e16f32", "line-width": 3, "line-opacity": 0.85 },
              });
            } catch (cause) {
              console.warn("[Caveman map] Could not draw place connections:", cause);
            }
          }
          try {
            map.setProjection({ type: "globe" });
            map.addControl(new GlobeControl(), "top-right");
          } catch (cause) {
            console.warn("[Caveman map] Globe projection unavailable; retaining the map:", cause);
          }
        });

        try {
          map.addControl(new NavigationControl({ showCompass: false }), "top-right");
        } catch (cause) {
          console.warn("[Caveman map] Navigation controls unavailable:", cause);
        }
        // Retain all provider credits, but start with the native information
        // button closed even in the large expanded view.
        try {
          map.addControl(new AttributionControl({ compact: true }), "bottom-right");
          // MapLibre may first create an EMPTY attribution and expand it later
          // when vector-source metadata arrives. Collapse only the FIRST
          // populated disclosure; never override the user's subsequent clicks.
          const collapseInitialAttribution = () => {
            const attribution = map.getContainer().querySelector<HTMLDetailsElement>(".maplibregl-ctrl-attrib");
            if (!attribution || attribution.classList.contains("maplibregl-attrib-empty") ||
                !attribution.classList.contains("maplibregl-compact")) return;
            attribution.removeAttribute("open");
            attribution.classList.remove("maplibregl-compact-show");
            map.off("styledata", collapseInitialAttribution);
            map.off("sourcedata", collapseInitialAttribution);
          };
          map.on("styledata", collapseInitialAttribution);
          map.on("sourcedata", collapseInitialAttribution);
          collapseInitialAttribution();
        } catch (cause) {
          console.warn("[Caveman map] Attribution controls unavailable:", cause);
        }
      } catch (cause) {
        console.error("[Caveman map] Could not initialize the map:", cause);
        if (!cancelled) setError("Map could not initialize. Check the connection or configured map provider.");
      }
    })();
    return () => {
      cancelled = true;
      mapRef.current = null;
      markersRef.current = [];
      mapMarkersRef.current = [];
      resizeObserver?.disconnect();
      activeMap?.remove();
    };
  }, [mapData]);

  return (
    <div className={expanded ? "cd-caveman-map relative h-full min-h-0 w-full" : "cd-caveman-map relative h-96 w-full"}>
      <div ref={containerRef} className="h-full w-full" aria-label="Interactive map with named location markers" />
      {!expanded && selectedPoint && selectedDetails && (
        <section aria-label={`Selected place: ${selectedPoint.label}`}
          className="absolute left-3 top-14 z-[5] flex max-h-[calc(100%-180px)] w-[min(350px,calc(100%-24px))] flex-col gap-2 overflow-y-auto rounded-xl border border-[#536780] bg-[#172438] p-3 text-[#e8f0fa] shadow-xl">
          <div className="flex items-start gap-3">
            {selectedDetails.imageUrl && <img src={selectedDetails.imageUrl} alt="" loading="lazy"
              className="h-16 w-20 shrink-0 rounded-lg object-cover" />}
            <div className="min-w-0 flex-1">
              <h3 className="pr-5 text-sm font-bold leading-snug">{selectedPoint.label}</h3>
              {(selectedDetails.category || selectedDetails.rating !== undefined) && (
                <p className="mt-1 text-xs text-[#bacade]">
                  {selectedDetails.rating !== undefined ? `★ ${selectedDetails.rating.toFixed(1)}` : ""}
                  {selectedDetails.rating !== undefined && selectedDetails.category ? " · " : ""}
                  {selectedDetails.category}
                </p>
              )}
            </div>
            <button type="button" onClick={() => onSelectPoint(null)} aria-label="Close selected place"
              className="absolute right-2 top-2 rounded-md p-1 text-[#d4e1f2] hover:bg-[#293b55]">
              <X size={16} aria-hidden="true" />
            </button>
          </div>
          {selectedDetails.description && <p className="line-clamp-2 text-xs leading-relaxed text-[#d2dfed]">{selectedDetails.description}</p>}
          <button type="button" onClick={() => onViewDetails(selectedIndex!)}
            className="self-start rounded-full border border-[#61758e] bg-[#24344b] px-3 py-1.5 text-xs text-white hover:bg-[#344c69]">
            View details
          </button>
        </section>
      )}
      {error && <p role="status" className="absolute bottom-6 left-3 right-3 rounded-panel bg-[var(--bg-elevated)] px-3 py-2 text-ui text-[var(--text-secondary)]">
        {error}
      </p>}
    </div>
  );
}

function PlaceCard({ details, selected, onSelect, onOpenSource }: {
  details: ReturnType<typeof placeCardFields>; selected: boolean;
  onSelect: () => void; onOpenSource: (url: string) => void;
}) {
  return (
    <div className={`flex items-center gap-2 border-b border-[var(--glass-border)] p-2 ${selected ? "bg-[var(--bg-hover)]" : ""}`}>
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <button type="button" onClick={onSelect} aria-label={`Show ${details.label} on map`}
          aria-pressed={selected}
          className="flex min-w-0 items-center gap-2 rounded-panel p-1 text-left hover:bg-[var(--bg-hover)]">
          {details.imageUrl ? <img src={details.imageUrl} alt="" loading="lazy" className="h-12 w-12 shrink-0 rounded-panel object-cover" /> :
            <span className="flex h-12 w-12 shrink-0 items-center justify-center rounded-panel bg-[var(--bg-hover)] text-[var(--text-secondary)]"><MapPin size={19} aria-hidden="true" /></span>}
          <span className="flex min-w-0 flex-1 flex-col gap-0.5">
            <span className="line-clamp-2 text-ui font-semibold leading-snug text-[var(--text-primary)]">{details.label}</span>
            {(details.category || details.rating !== undefined) && (
              <span className="truncate text-meta text-[var(--text-secondary)]">
                {details.rating !== undefined ? `★ ${details.rating.toFixed(1)}` : ""}
                {details.rating !== undefined && details.category ? " · " : ""}
                {details.category ?? ""}
              </span>
            )}
            {selected && details.address && <span className="text-meta text-[var(--text-secondary)]">{details.address}</span>}
          </span>
        </button>
        {details.photoPageUrl && details.photoCredit &&
          <a href={details.photoPageUrl} target="_blank" rel="noopener noreferrer"
            onClick={(event) => { event.preventDefault(); onOpenSource(details.photoPageUrl!); }}
            className="truncate px-1 text-[10px] text-[var(--text-secondary)] hover:underline" title={details.photoCredit}>
            {details.photoCredit}
          </a>}
      </div>
      {details.websiteUrl && <a href={details.websiteUrl} target="_blank" rel="noopener noreferrer"
        onClick={(event) => { event.preventDefault(); onOpenSource(details.websiteUrl!); }}
        className="shrink-0 rounded-panel border border-[var(--glass-border)] px-2 py-1 text-meta text-[var(--text-primary)] hover:bg-[var(--bg-hover)]">
        Website
      </a>}
    </div>
  );
}

const INLINE_CARD_GAP = 8;
const INLINE_CARD_MIN_WIDTH = 208;
const INLINE_CARD_MAX_WIDTH = 256;
const INLINE_CARD_NAV_WIDTH = 72;

// Size the viewport to a whole number of complete cards. Never leave the
// first few pixels of an extra card visible at the right edge.
export function inlinePlaceCardLayout(width: number, count: number) {
  const available = Math.max(140, width - INLINE_CARD_NAV_WIDTH);
  const visibleCount = Math.min(count, Math.max(1,
    Math.floor((available + INLINE_CARD_GAP) / (INLINE_CARD_MIN_WIDTH + INLINE_CARD_GAP))));
  const cardWidth = Math.max(140, Math.min(INLINE_CARD_MAX_WIDTH,
    Math.floor((available - INLINE_CARD_GAP * (visibleCount - 1)) / visibleCount)));
  return { cardWidth, visibleCount, viewportWidth: cardWidth * visibleCount + INLINE_CARD_GAP * (visibleCount - 1) };
}

function InlinePlaceCards({ points, shownDetails, selectedIndex, onSelect, onOpenSource }: {
  points: CavemanMapPoint[];
  shownDetails: Record<number, OpenPlaceDetails | null>;
  selectedIndex: number | null;
  onSelect: (index: number) => void;
  onOpenSource: (url: string) => void;
}) {
  const hostRef = useRef<HTMLDivElement>(null);
  const dragRef = useRef<{ pointerId: number; startX: number; deltaX: number; dragging: boolean } | null>(null);
  const suppressClickRef = useRef(false);
  const [dragOffset, setDragOffset] = useState(0);
  const [layout, setLayout] = useState(() => inlinePlaceCardLayout(864, points.length));
  const [startIndex, setStartIndex] = useState(0);
  const maxStart = Math.max(0, points.length - layout.visibleCount);

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const update = () => setLayout(inlinePlaceCardLayout(host.clientWidth, points.length));
    update();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(update);
    observer.observe(host);
    return () => observer.disconnect();
  }, [points.length]);

  useEffect(() => {
    setStartIndex((current) => Math.min(current, maxStart));
  }, [maxStart]);

  useEffect(() => {
    if (selectedIndex === null) return;
    setStartIndex((current) => selectedIndex < current ? selectedIndex
      : selectedIndex >= current + layout.visibleCount
        ? Math.min(maxStart, selectedIndex - layout.visibleCount + 1)
        : current);
  }, [selectedIndex, layout.visibleCount, maxStart]);

  const finishDrag = (event: React.PointerEvent<HTMLDivElement>, cancelled = false) => {
    const drag = dragRef.current;
    if (!drag || drag.pointerId !== event.pointerId) return;
    if (drag.dragging) {
      if (!cancelled) {
        const steps = Math.max(1, Math.round(Math.abs(drag.deltaX) / (layout.cardWidth + INLINE_CARD_GAP)));
        setStartIndex((current) => Math.max(0, Math.min(maxStart, current + (drag.deltaX < 0 ? steps : -steps))));
        suppressClickRef.current = true;
      }
      if (event.currentTarget.hasPointerCapture?.(event.pointerId)) {
        event.currentTarget.releasePointerCapture(event.pointerId);
      }
    }
    dragRef.current = null;
    setDragOffset(0);
  };

  return (
    <div ref={hostRef} className="absolute bottom-3 left-3 right-12 z-10 flex items-center gap-1"
      aria-label="Mapped place carousel">
      <div className="flex w-7 shrink-0 justify-center">
        {startIndex > 0 && <button type="button" aria-label="Previous mapped place" title="Previous place"
          onClick={() => setStartIndex((current) => Math.max(0, current - 1))}
          className="flex h-9 w-7 items-center justify-center rounded-full bg-[var(--bg-elevated)]/85 text-[var(--text-primary)] opacity-65 shadow-lg hover:opacity-100 focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)]">
          <ChevronLeft size={19} aria-hidden="true" />
        </button>}
      </div>
      <div role="list" aria-label="Inline mapped places"
        className="overflow-hidden rounded-xl"
        style={{ width: layout.viewportWidth, maxWidth: "100%", touchAction: "pan-y", cursor: dragOffset ? "grabbing" : "grab" }}
        onDragStart={(event) => event.preventDefault()}
        onPointerDown={(event) => {
          if (event.button !== 0) return;
          suppressClickRef.current = false;
          dragRef.current = { pointerId: event.pointerId, startX: event.clientX, deltaX: 0, dragging: false };
        }}
        onPointerMove={(event) => {
          const drag = dragRef.current;
          if (!drag || drag.pointerId !== event.pointerId) return;
          drag.deltaX = event.clientX - drag.startX;
          if (!drag.dragging && Math.abs(drag.deltaX) > 6) {
            drag.dragging = true;
            event.currentTarget.setPointerCapture?.(event.pointerId);
          }
          if (drag.dragging) setDragOffset(drag.deltaX);
        }}
        onPointerUp={(event) => finishDrag(event)}
        onPointerCancel={(event) => finishDrag(event, true)}
        onClickCapture={(event) => {
          if (!suppressClickRef.current) return;
          event.preventDefault();
          event.stopPropagation();
          suppressClickRef.current = false;
        }}>
        <div className="flex gap-2"
          style={{
            width: "max-content",
            transform: `translateX(${-startIndex * (layout.cardWidth + INLINE_CARD_GAP) + dragOffset}px)`,
            transition: dragOffset ? "none" : "transform 180ms ease-out",
          }}>
          {points.map((point, index) => <div key={index} role="listitem" data-place-index={index}
            style={{ width: layout.cardWidth }}
            className={`shrink-0 overflow-hidden rounded-xl border bg-[var(--bg-elevated)] shadow-lg ${selectedIndex === index ? "border-[var(--mode-accent)]" : "border-[var(--glass-border)]"}`}>
            <PlaceCard details={placeCardFields(point, shownDetails[index])} selected={selectedIndex === index}
              onSelect={() => onSelect(index)} onOpenSource={onOpenSource} />
          </div>)}
        </div>
      </div>
      <div className="flex w-7 shrink-0 justify-center">
        {startIndex < maxStart && <button type="button" aria-label="Next mapped place" title="Next place"
          onClick={() => setStartIndex((current) => Math.min(maxStart, current + 1))}
          className="flex h-9 w-7 items-center justify-center rounded-full bg-[var(--bg-elevated)]/85 text-[var(--text-primary)] opacity-65 shadow-lg hover:opacity-100 focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)]">
          <ChevronRight size={19} aria-hidden="true" />
        </button>}
      </div>
    </div>
  );
}

function PlacePhotos({ label, photos, onOpenSource }: {
  label: string; photos: OpenPlacePhoto[]; onOpenSource: (url: string) => void;
}) {
  const [selected, setSelected] = useState(0);
  const [viewerOpen, setViewerOpen] = useState(false);
  const index = Math.min(selected, photos.length - 1);
  const photo = photos[index];
  if (!photo) return null;
  return (
    <section aria-label={`Photos of ${label}`} className="shrink-0">
      <button type="button" aria-label={`Expand photo ${index + 1} of ${photos.length} of ${label}`}
        onClick={() => setViewerOpen(true)} className="relative block w-full focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)]">
        <img src={photo.imageUrl} alt={`${label} — photo ${index + 1} of ${photos.length}`}
          className="h-48 w-full object-cover" />
        <Maximize2 size={18} aria-hidden="true" className="absolute bottom-2 right-2 rounded bg-black/75 p-0.5 text-white" />
      </button>
      {photos.length > 1 && <div className="flex gap-2 overflow-x-auto p-2">
        {photos.map((item, position) => <button key={item.photoPageUrl} type="button"
          aria-label={`Show photo ${position + 1} of ${photos.length}`} aria-pressed={position === index}
          onClick={() => setSelected(position)}
          className={`shrink-0 overflow-hidden rounded-panel border-2 focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)] ${position === index ? "border-[var(--mode-accent)]" : "border-transparent"}`}>
          <img src={item.imageUrl} alt="" loading="lazy" className="h-12 w-16 object-cover" />
        </button>)}
      </div>}
      <a href={photo.photoPageUrl} target="_blank" rel="noopener noreferrer"
        onClick={(event) => {
          event.preventDefault();
          onOpenSource(photo.photoPageUrl);
        }}
        className="block px-3 py-2 text-xs text-[var(--text-secondary)] underline-offset-2 hover:underline">
        {photo.photoCredit}
      </a>
      {viewerOpen && <PlacePhotoViewer label={label} photos={photos} initialIndex={index}
        onOpenSource={onOpenSource}
        onClose={() => setViewerOpen(false)} />}
    </section>
  );
}

function PlacePhotoViewer({ label, photos, initialIndex, onClose, onOpenSource }: {
  label: string; photos: OpenPlacePhoto[]; initialIndex: number;
  onClose: () => void; onOpenSource: (url: string) => void;
}) {
  return <SharedImageViewer title={`Photos of ${label}`} initialIndex={initialIndex}
    images={photos.map((photo) => ({ src: photo.imageUrl, alt: label,
      credit: photo.photoCredit, sourceUrl: photo.photoPageUrl }))}
    onOpenSource={onOpenSource} onClose={onClose} />;
}
export default function CavemanMapLibreMap({ points, connectPoints }: {
  points: CavemanMapPoint[];
  connectPoints: boolean;
}) {
  const sessionId = useContext(CavemanBrowserContext);
  const [expanded, setExpanded] = useState(false);
  const [selectedIndex, setSelectedIndex] = useState<number | null>(null);
  const [placeDetails, setPlaceDetails] = useState<Record<number, OpenPlaceDetails | null>>({});
  const [previews, setPreviews] = useState<Record<number, OpenPlaceDetails | null>>(() =>
    Object.fromEntries(points.map((point, index) => [index, getCachedOpenPlacePreview(point)])));
  const [retryingPreviews, setRetryingPreviews] = useState<Record<number, boolean>>({});
  const expandButtonRef = useRef<HTMLButtonElement>(null);
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  // OpenUI can re-evaluate array props while streaming; keep one map instance
  // until the actual location data changes.
  const signature = JSON.stringify({ points, connectPoints });
  const mapData = useMemo(() => ({ points, connectPoints }), [signature]);
  const shownDetails = useMemo(() => Object.fromEntries(mapData.points.map((_, index) => {
    const preview = previews[index];
    const details = placeDetails[index];
    return [index, details ? { ...preview, ...details,
      // An earlier selected-place lookup may have failed while the preview
      // worker was throttled. Its stale status must not override a later
      // successful automatic retry.
      status: preview && (!preview.status || preview.status === "ok")
        ? "ok" : details.status ?? preview?.status,
      description: details.description || preview?.description,
      descriptionSource: details.description ? details.descriptionSource : preview?.descriptionSource,
      photos: details.photos?.length ? details.photos : preview?.photos,
      imageUrl: details.photos?.length ? details.imageUrl : preview?.imageUrl || details.imageUrl,
      photoPageUrl: details.photos?.length ? details.photoPageUrl : preview?.photoPageUrl || details.photoPageUrl,
      photoCredit: details.photos?.length ? details.photoCredit : preview?.photoCredit || details.photoCredit,
      verifiedLocation: preview?.verifiedLocation || details.verifiedLocation,
    } : preview ?? details];
  })), [mapData, previews, placeDetails]);
  // Do not overwrite model-authored OpenUI input. Only the map's displayed
  // geometry is corrected using authenticated point-landmark coordinates.
  const correctedPoints = useMemo(() => mapData.points.map((point, index) => {
    const verified = verifiedMapLocation(point, shownDetails[index]);
    return verified ? { ...point, latitude: verified.latitude, longitude: verified.longitude } : point;
  }), [mapData, shownDetails]);

  // Use restored metadata immediately, and rate-limit one background worker
  // per map. A 429/503 schedules a bounded retry after the provider cooldown.
  // Do not query Overpass until a user selects a specific place.
  useEffect(() => {
    const controller = new AbortController();
    void loadMapPlacePreviews(mapData.points, getOpenPlacePreview, (index, result, retryScheduled) => {
      setPreviews((current) => ({ ...current, [index]: result ?? current[index] ?? null }));
      setRetryingPreviews((current) => ({ ...current, [index]: retryScheduled }));
    }, controller.signal);
    return () => controller.abort();
  }, [mapData]);

  // Optional lookup is driven by an explicit marker/list selection, never by
  // loading a map or by iterating through the model's full route.
  useEffect(() => {
    if (selectedIndex === null || Object.prototype.hasOwnProperty.call(placeDetails, selectedIndex)) return;
    const point = mapData.points[selectedIndex];
    if (!point) return;
    let active = true;
    void getOpenPlaceDetails(point).then((details) => {
      if (active) setPlaceDetails((current) => ({ ...current, [selectedIndex]: details }));
    });
    return () => { active = false; };
  }, [selectedIndex, mapData, placeDetails]);

  useEffect(() => {
    setSelectedIndex(null);
    setPreviews(Object.fromEntries(mapData.points.map((point, index) =>
      [index, getCachedOpenPlacePreview(point)])));
    setRetryingPreviews({});
    setPlaceDetails({});
  }, [mapData]);

  const viewDetails = useCallback((index: number) => { setSelectedIndex(index); setExpanded(true); }, []);
  const openExternal = (url: string) => {
    if (!sessionId) {
      console.warn("[Caveman map] Session browser unavailable; refusing system-browser fallback.");
      return;
    }
    setExpanded(false);
    void openUrlInSessionBrowser(url, sessionId)
      .catch((error) => console.warn("[Caveman map] Unable to open session browser:", error));
  };

  useEffect(() => {
    if (!expanded) return;
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    closeButtonRef.current?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setExpanded(false);
    };
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.body.style.overflow = previousOverflow;
      document.removeEventListener("keydown", onKeyDown);
      expandButtonRef.current?.focus();
    };
  }, [expanded]);

  return (
    <>
      <div className="min-w-0 overflow-hidden rounded-panel border border-[var(--glass-border)]" data-caveman-maplibre>
        <div className="relative">
          <MapCanvas mapData={mapData} correctedPoints={correctedPoints} selectedIndex={selectedIndex} onSelectPoint={setSelectedIndex} onViewDetails={viewDetails} placeDetails={shownDetails} />
          <InlinePlaceCards points={points} shownDetails={shownDetails} selectedIndex={selectedIndex}
            onSelect={setSelectedIndex} onOpenSource={openExternal} />
          <button ref={expandButtonRef} type="button" aria-label="Expand map" title="Expand map"
            onClick={() => setExpanded(true)}
            className="absolute left-3 top-3 z-10 flex h-9 w-9 items-center justify-center rounded-panel border border-[var(--glass-border)] bg-[var(--bg-elevated)] text-[var(--text-primary)] shadow-md hover:bg-[var(--bg-hover)] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--mode-accent)]">
            <Maximize2 size={17} aria-hidden="true" />
          </button>
        </div>
        {connectPoints && <p className="px-3 py-1 text-ui text-[var(--text-secondary)]">
          Lines connect markers directly; they are not walking or driving directions.
        </p>}
      </div>
      {expanded && createPortal(
        <div className="fixed inset-0 z-[1100] flex items-center justify-center bg-black/80 p-3 backdrop-blur-sm sm:p-5"
          onMouseDown={(event) => { if (event.target === event.currentTarget) setExpanded(false); }}>
          <section role="dialog" aria-modal="true" aria-label="Expanded interactive map"
            className="flex h-full min-h-0 w-full flex-col overflow-hidden rounded-overlay border border-[var(--glass-border)] bg-[var(--bg-elevated)] shadow-2xl">
            <header className="flex shrink-0 items-center justify-between gap-3 border-b border-[var(--glass-border)] px-4 py-3">
              <span className="text-subhead font-semibold text-[var(--text-primary)]">Interactive map</span>
              <button ref={closeButtonRef} type="button" aria-label="Close expanded map"
                onClick={() => setExpanded(false)}
                className="flex h-9 w-9 items-center justify-center rounded-panel border border-[var(--glass-border)] text-[var(--text-primary)] hover:bg-[var(--bg-hover)] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--mode-accent)]">
                <X size={18} aria-hidden="true" />
              </button>
            </header>
            <div className="flex min-h-0 flex-1 flex-col md:flex-row">
              <div className="min-h-0 min-w-0 flex-1">
                <MapCanvas mapData={mapData} correctedPoints={correctedPoints} expanded selectedIndex={selectedIndex} onSelectPoint={setSelectedIndex} onViewDetails={viewDetails} placeDetails={shownDetails} />
              </div>
              <aside aria-label="Mapped places" className="flex h-[43%] w-full shrink-0 flex-col border-t border-[var(--glass-border)] bg-[var(--bg-elevated)] md:h-full md:w-[min(410px,34vw)] md:border-l md:border-t-0">
                {selectedIndex !== null && points[selectedIndex] ? (() => {
                  const point = points[selectedIndex];
                  const detail = placeCardFields(point, shownDetails[selectedIndex]);
                  return (
                    <div aria-label={`Place details for ${point.label}`} className="flex min-h-0 flex-1 flex-col overflow-y-auto">
                      <button type="button" onClick={() => setSelectedIndex(null)}
                        className="flex shrink-0 items-center gap-2 border-b border-[var(--glass-border)] px-4 py-3 text-ui text-[var(--text-primary)] hover:bg-[var(--bg-hover)]">
                        <ArrowLeft size={16} aria-hidden="true" /> All {points.length} places
                      </button>
                      {detail.photos.length ? <PlacePhotos key={`${signature}:${selectedIndex}`} label={point.label} photos={detail.photos} onOpenSource={openExternal} /> :
                        detail.imageUrl ? <img src={detail.imageUrl} alt={point.label} className="h-48 w-full shrink-0 object-cover" /> :
                        <div className="flex h-24 shrink-0 items-center justify-center bg-[var(--bg-hover)] px-4 text-center text-ui text-[var(--text-secondary)]">
                          {shownDetails[selectedIndex]?.status === "rate_limited"
                            ? retryingPreviews[selectedIndex]
                              ? "Photo service is busy. Retrying automatically after its cooldown…"
                              : "Photo service is rate limited. Reopen the map to try again."
                            : !Object.prototype.hasOwnProperty.call(placeDetails, selectedIndex) ? "Loading place photos…"
                              : shownDetails[selectedIndex] === null ? "Place photos unavailable; location not verified" : "No place photo available"}
                        </div>}
                      {!Object.prototype.hasOwnProperty.call(placeDetails, selectedIndex) &&
                        detail.photos.length > 0 && (
                        <p role="status" className="px-3 py-1 text-xs text-[var(--text-secondary)]">
                          Loading more place photos…
                        </p>
                      )}
                      <div className="flex flex-col gap-3 p-4">
                        <h3 className="text-xl font-bold leading-tight text-[var(--text-primary)]">{point.label}</h3>
                        {(detail.category || detail.rating !== undefined) &&
                          <p className="text-ui text-[var(--text-secondary)]">{detail.rating !== undefined ? `★ ${detail.rating.toFixed(1)}` : ""}{detail.rating !== undefined && detail.category ? " · " : ""}{detail.category}</p>}
                        <div className="flex flex-wrap gap-2">
                          {detail.websiteUrl && <button type="button" onClick={() => openExternal(detail.websiteUrl!)} className="rounded-full border border-[var(--glass-border)] px-4 py-2 text-ui text-[var(--text-primary)] hover:bg-[var(--bg-hover)]">Website</button>}
                        </div>
                        {!Object.prototype.hasOwnProperty.call(placeDetails, selectedIndex) &&
                          !detail.description && <p role="status" className="text-ui text-[var(--text-secondary)]">Loading place description…</p>}
                        {detail.description && <p className="text-ui leading-relaxed text-[var(--text-primary)]">{detail.description}</p>}
                        {(verifiedMapLocation(point, shownDetails[selectedIndex])?.distanceMeters ?? 0) > 25 &&
                          <p className="text-meta text-[var(--text-secondary)]">
                            Map marker adjusted to a verified Wikidata landmark location.
                          </p>}
                        {detail.description && detail.descriptionSource && <button type="button"
                          className="self-start text-xs text-[var(--text-secondary)] underline-offset-2 hover:underline"
                          onClick={() => detail.descriptionSource === "Wikipedia" && detail.wikipediaUrl
                            ? openExternal(detail.wikipediaUrl)
                            : detail.descriptionSource === "Wikidata" && detail.wikidataUrl
                              ? openExternal(detail.wikidataUrl)
                              : detail.osmUrl && openExternal(detail.osmUrl)}>
                          Description: {detail.descriptionSource}
                        </button>}
                        {detail.address && <p className="text-ui text-[var(--text-secondary)]">{detail.address}</p>}
                        {detail.openingHours && <p className="text-ui text-[var(--text-secondary)]">Hours: {detail.openingHours}</p>}
                        {detail.phone && <p className="text-ui text-[var(--text-secondary)]">Phone: {detail.phone}</p>}
                        {!detail.photos.length && detail.photoPageUrl && detail.photoCredit && <button type="button" onClick={() => openExternal(detail.photoPageUrl!)}
                          className="self-start text-left text-xs text-[var(--text-secondary)] underline-offset-2 hover:underline">{detail.photoCredit} <ExternalLink size={11} className="inline" /></button>}
                        {Object.prototype.hasOwnProperty.call(placeDetails, selectedIndex) && shownDetails[selectedIndex] === null && !point.category && !point.imageUrl &&
                          <p className="text-xs text-[var(--text-secondary)]">Place identity or location could not be verified from open data.</p>}
                      </div>
                    </div>
                  );
                })() : <>
                <h3 className="shrink-0 border-b border-[var(--glass-border)] px-3 py-2 text-ui font-semibold text-[var(--text-primary)]">
                  {points.length} {points.length === 1 ? "place" : "places"}
                </h3>
                <div className="min-h-0 flex-1 overflow-auto">
                  {points.map((point, index) => <PlaceCard key={index}
                    details={placeCardFields(point, shownDetails[index])} selected={selectedIndex === index}
                    onSelect={() => setSelectedIndex(index)} onOpenSource={openExternal} />)}
                </div>
                </>}
              </aside>
            </div>
            {connectPoints && <p className="shrink-0 border-t border-[var(--glass-border)] px-4 py-2 text-ui text-[var(--text-secondary)]">
              Lines connect markers directly; they are not walking or driving directions.
            </p>}
          </section>
        </div>,
        document.body,
      )}
    </>
  );
}
