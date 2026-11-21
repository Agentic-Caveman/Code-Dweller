/** Optional, click-triggered POI enrichment for Caveman maps. MapLibre is just
 * the renderer. Never bulk-search all generated markers or infer a rating. */
import { invoke, isTauri } from "@tauri-apps/api/core";
import { readPersistedPlaceMedia, savePersistedPlaceMedia } from "./persistedPlaceMedia";
export interface MapPlaceLocation {
  label: string;
  latitude: number;
  longitude: number;
}

export interface OpenPlacePhoto {
  imageUrl: string;
  photoPageUrl: string;
  photoCredit: string;
}

export interface OpenPlaceDetails {
  status?: "ok" | "partial" | "rate_limited";
  /** Provider-defined backoff. Never poll before this delay after a 429/503. */
  retryAfterSeconds?: number;
  message?: string;
  category?: string;
  description?: string;
  address?: string;
  openingHours?: string;
  phone?: string;
  websiteUrl?: string;
  imageUrl?: string;
  photoPageUrl?: string;
  photoCredit?: string;
  osmUrl?: string;
  wikidataUrl?: string;
  wikipediaUrl?: string;
  wikipediaTitle?: string;
  descriptionSource?: "Wikipedia" | "Wikidata" | "OpenStreetMap";
  photos?: OpenPlacePhoto[];
  commonsCategory?: string;
  /** Verified named point, not a nearby guess or a large feature centroid. */
  verifiedLocation?: {
    latitude: number;
    longitude: number;
    wikidataId: string;
    source: "Wikidata";
  };
}

const MAX_CORRECTION_DISTANCE_METERS = 1000;

function distanceBetweenMeters(a: Pick<MapPlaceLocation, "latitude" | "longitude">,
  b: Pick<MapPlaceLocation, "latitude" | "longitude">): number {
  const phi1 = a.latitude * Math.PI / 180;
  const phi2 = b.latitude * Math.PI / 180;
  const dPhi = phi2 - phi1;
  const dLambda = (b.longitude - a.longitude) * Math.PI / 180;
  const haversine = Math.sin(dPhi / 2) ** 2 +
    Math.cos(phi1) * Math.cos(phi2) * Math.sin(dLambda / 2) ** 2;
  return 12_742_000 * Math.asin(Math.min(1, Math.sqrt(haversine)));
}

/** Only native name-and-coordinate-verified point landmarks can relocate an
 * AI-authored marker. Never use the closest arbitrary OSM feature or an
 * unverified frontend/browser response to move a map pin. */
export function verifiedMapLocation(point: MapPlaceLocation, details?: OpenPlaceDetails | null):
  { latitude: number; longitude: number; distanceMeters: number } | null {
  const candidate = details?.verifiedLocation;
  if (!candidate || candidate.source !== "Wikidata" || !/^Q[1-9]\d{0,11}$/.test(candidate.wikidataId) ||
      !Number.isFinite(candidate.latitude) || !Number.isFinite(candidate.longitude) ||
      Math.abs(candidate.latitude) > 90 || Math.abs(candidate.longitude) > 180 ||
      !Number.isFinite(point.latitude) || !Number.isFinite(point.longitude) ||
      Math.abs(point.latitude) > 90 || Math.abs(point.longitude) > 180) return null;
  const distanceMeters = distanceBetweenMeters(point, candidate);
  return distanceMeters <= MAX_CORRECTION_DISTANCE_METERS
    ? { latitude: candidate.latitude, longitude: candidate.longitude, distanceMeters } : null;
}

interface OSMElement {
  type: "node" | "way" | "relation";
  id: number;
  tags?: Record<string, string>;
}

// Public servers are best-effort and not guaranteed for a deployed app. Allow
// switching to a self-hosted instance without changing the renderer.
const OVERPASS_URL = import.meta.env.VITE_CODE_DWELLER_OVERPASS_URL?.trim() ||
  "https://overpass.private.coffee/api/interpreter";

const cache = new Map<string, { result: OpenPlaceDetails | null; until: number }>();
const inflight = new Map<string, Promise<OpenPlaceDetails | null>>();
const previewCache = new Map<string, { result: OpenPlaceDetails | null; until: number }>();
const previewInflight = new Map<string, Promise<OpenPlaceDetails | null>>();
const SUCCESS_TTL_MS = 24 * 60 * 60 * 1000;
const EMPTY_TTL_MS = 10 * 60 * 1000;
const MAX_PHOTOS = 8;
let lastQueryStart = 0;
let queryQueue: Promise<unknown> = Promise.resolve();
let wikimediaQueue: Promise<unknown> = Promise.resolve();
let nextWikimediaRequest = 0;
let wikimediaRetryAt = 0;

function fetchWikimedia(url: string): Promise<Response> {
  const request = wikimediaQueue.catch(() => {}).then(async () => {
    if (Date.now() < wikimediaRetryAt) throw new Error("Wikimedia is temporarily rate limited");
    for (let attempt = 0; ; attempt++) {
      const gap = Math.max(nextWikimediaRequest, wikimediaRetryAt) - Date.now();
      if (gap > 0) await new Promise<void>((resolve) => setTimeout(resolve, gap));
      nextWikimediaRequest = Date.now() + 500;
      const response = await fetch(url, { signal: AbortSignal.timeout(9000) });
      if (response.ok) return response;
      if (response.status === 429 || response.status === 503) {
        const retry = response.headers?.get("Retry-After");
        const delay = retry && /^\d+$/.test(retry) ? Number(retry) * 1000
          : retry ? Date.parse(retry) - Date.now() : 60000;
        wikimediaRetryAt = Date.now() + (Number.isFinite(delay) ? Math.max(1000, delay) : 60000);
        if (attempt === 0 && wikimediaRetryAt - Date.now() <= 5000) continue;
      }
      throw new Error(`Wikimedia request failed: ${response.status}`);
    }
  });
  wikimediaQueue = request;
  return request;
}

function placeKey(point: MapPlaceLocation): string {
  return `${normalizedName(placeLookupName(point.label))}:${point.latitude.toFixed(5)}:${point.longitude.toFixed(5)}`;
}

export function safePlaceUrl(url: unknown): string | undefined {
  if (typeof url !== "string" || !url.trim()) return undefined;
  try {
    const parsed = new URL(url.trim());
    return parsed.protocol === "https:" ? parsed.toString() : undefined;
  } catch { return undefined; }
}

function normalizedName(name: string): string {
  return name.normalize("NFKD").replace(/[\u0300-\u036f]/g, "")
    .toLowerCase().replace(/[^a-z0-9]+/g, " ").trim().replace(/^the /, "");
}

/** The model may label a stop "4 · Belvedere Castle". Keep that label in
 * the map, but search open-data catalogs for the underlying place name.
 * Strip only recognizable route prefixes, not numbered street/place names. */
export function placeLookupName(label: string): string {
  return label.trim()
    .replace(/^(?:(?:stop|waypoint)\s+)?\d{1,2}\s*(?:[.)·•:—–-]\s*|→\s*)/i, "")
    .replace(/^(?:start|finish|end)\s*[—–:-]\s*/i, "")
    .replace(/^.*\s+·\s+/, "")
    // "Bethesda Fountain & Terrace (72nd)" identifies a stop near 72nd
    // Street; the parenthetical ordinal is not part of the place name.
    .replace(/\s*\(\s*\d{1,3}(?:st|nd|rd|th)\s*\)\s*$/i, "")
    // A waypoint's street-range caption is location context, not part of its
    // name: "The Reservoir (86th–96th)" should search as "The Reservoir".
    .replace(/\s*\(\s*\d{1,3}(?:st|nd|rd|th)\s*[-–—]\s*\d{1,3}(?:st|nd|rd|th)(?:\s+(?:street|st\.?|avenue|ave\.?))?\s*\)\s*$/i, "")
    .replace(/\s*\(\d{1,3}(?:st|nd|rd|th)?[\s\S]*\b(?:street|st|avenue|ave)\.?\)\s*$/i, "")
    .replace(/\s*[:—–]\s*(?:(?:north|south|east|west)(?:east|west)?(?:ern)?\s+)?(?:side|shore|entrance|end)\s*$/i, "")
    .trim();
}

function lookupNames(label: string): string[] {
  const names = placeLookupName(label).split(/\s+\/\s+|\s*→\s*/).map(placeLookupName);
  const parts = label.split(/\s+·\s+/).map(part => part.trim());
  const city = parts[parts.length - 2];
  // Preserve disambiguation for labels such as "Florence · Cathedral".
  if (city && !/^\d+$/.test(city)) names.push(`${city} ${parts[parts.length - 1]}`);
  return [...new Set(names)]
    .filter((name) => normalizedName(name).length >= 3).slice(0, 3);
}

function nameMatches(label: string, tags: Record<string, string>): boolean {
  const expected = lookupNames(label).map(normalizedName);
  return [tags.name, tags["name:en"], tags.alt_name, tags.official_name]
    .filter((name): name is string => typeof name === "string")
    .some((name) => name.split(";").some((variant) => expected.includes(normalizedName(variant))));
}

/** Never enrich a marker with the merely-nearest unrelated named POI. */
export function matchOpenStreetMapPlace(label: string, elements: OSMElement[]): OSMElement | undefined {
  return elements.find((element) =>
    ["node", "way", "relation"].includes(element.type) && Number.isSafeInteger(element.id) &&
    element.id > 0 && element.tags && nameMatches(label, element.tags));
}

function osmCategory(tags: Record<string, string>): string | undefined {
  const kind = tags.tourism || tags.historic || tags.amenity || tags.leisure || tags.shop || tags.natural;
  return kind?.replace(/_/g, " ").replace(/^./, (letter) => letter.toUpperCase());
}

function osmAddress(tags: Record<string, string>): string | undefined {
  const street = [tags["addr:housenumber"], tags["addr:street"]].filter(Boolean).join(" ");
  const parts = [street, tags["addr:city"], tags["addr:postcode"]].filter(Boolean);
  return parts.length ? parts.join(", ") : undefined;
}

export function detailsFromOSM(element: OSMElement): OpenPlaceDetails {
  const tags = element.tags ?? {};
  const wikipediaTitle = tags.wikipedia?.startsWith("en:") &&
    tags.wikipedia.length <= 200 && !/[|#\n\r]/.test(tags.wikipedia)
    ? tags.wikipedia.slice(3) : undefined;
  return {
    category: osmCategory(tags),
    description: tags["description:en"] || tags.description,
    ...((tags["description:en"] || tags.description) ? { descriptionSource: "OpenStreetMap" as const } : {}),
    address: osmAddress(tags),
    openingHours: tags.opening_hours,
    phone: tags["contact:phone"] || tags.phone,
    websiteUrl: safePlaceUrl(tags["contact:website"] || tags.website),
    osmUrl: `https://www.openstreetmap.org/${element.type}/${element.id}`,
    ...(wikipediaTitle ? {
      wikipediaTitle,
      wikipediaUrl: `https://en.wikipedia.org/wiki/${encodeURIComponent(wikipediaTitle.replace(/ /g, "_"))}`,
    } : {}),
  };
}

function plainCredit(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const simplified = value.replace(/<[^>]+>/g, " ")
    .replace(/&amp;/g, "&").replace(/&quot;/g, '"')
    .replace(/&#39;|&apos;/g, "'").replace(/&nbsp;/g, " ")
    .replace(/\s+/g, " ").trim();
  return simplified ? simplified.slice(0, 120) : undefined;
}

function uniquePhotos(photos: OpenPlacePhoto[]): OpenPlacePhoto[] {
  return photos.filter((photo, index) => photos.findIndex((other) => other.photoPageUrl === photo.photoPageUrl) === index)
    .slice(0, MAX_PHOTOS);
}

/** Depict the place before architectural plans, maps, or archive scans.
 * Wikimedia doesn't expose a semantic photo rank, so this only reorders
 * clearly labelled non-photographs; unknown files remain eligible. */
export function rankCommonsPhotos(photos: OpenPlacePhoto[]): OpenPlacePhoto[] {
  const score = (photo: OpenPlacePhoto): number => {
    let filename = "";
    try { filename = decodeURIComponent(new URL(photo.photoPageUrl).pathname); } catch { /* Leave unranked. */ }
    if (/\b(plan|blueprint|diagram|drawing|sketch|engraving|floor.?plan|map|postcard|archive|section|elevation|layout|historical|historic|189\d|19[01]\d)\b/i.test(filename)) return -2;
    if (/\b(photo|photograph|view|panorama|garden|terrace|fountain|castle|park)\b/i.test(filename)) return 1;
    return 0;
  };
  return photos.map((photo, index) => ({ photo, index, score: score(photo) }))
    .sort((a, b) => b.score - a.score || a.index - b.index).map(({ photo }) => photo);
}

function photoFields(photos: OpenPlacePhoto[]): Partial<OpenPlaceDetails> {
  return photos.length ? { ...photos[0], photos } : {};
}

async function commonsPhotos(files: string[], category?: string): Promise<OpenPlacePhoto[]> {
  if (!files.length && !category) return [];
  const params = new URLSearchParams({
    action: "query", prop: "imageinfo", iiprop: "url|extmetadata|mime",
    iiurlwidth: "800", format: "json", origin: "*",
    ...(category ? { generator: "search", gsrsearch: `deepcat:${JSON.stringify(category.replace(/^Category:/, ""))} intitle:${JSON.stringify(category.replace(/^Category:/, ""))} filetype:bitmap -intitle:replica -intitle:model`, gsrnamespace: "6", gsrlimit: "16" }
      : { titles: [...new Set(files)].slice(0, MAX_PHOTOS).join("|") }),
  });
  const response = await fetchWikimedia(`https://commons.wikimedia.org/w/api.php?${params}`);
  if (!response.ok) return [];
  const payload = await response.json() as { query?: { pages?: Record<string, { title?: string; imageinfo?: Array<{
    thumburl?: string; descriptionurl?: string; mime?: string;
    extmetadata?: Record<string, { value?: string }>;
  }> }> } };
  const pages = Object.values(payload.query?.pages ?? {});
  if (!category) pages.sort((a, b) => files.indexOf(a.title ?? "") - files.indexOf(b.title ?? ""));
  return uniquePhotos(rankCommonsPhotos(pages.flatMap((page) => {
    const info = page.imageinfo?.[0];
    const imageUrl = safePlaceUrl(info?.thumburl);
    const photoPageUrl = safePlaceUrl(info?.descriptionurl);
    const artist = plainCredit(info?.extmetadata?.Artist?.value);
    const license = plainCredit(info?.extmetadata?.LicenseShortName?.value);
    if (!imageUrl || !photoPageUrl || !license || (info?.mime && !/^image\/(jpeg|png|webp)$/.test(info.mime))) return [];
    return [{ imageUrl, photoPageUrl,
      photoCredit: [artist ? `Photo: ${artist}` : "Wikimedia Commons", license].join(" · ") }];
  })));
}

/** Request a larger Commons thumbnail only when a user opens a photo.
 * Never synthesize Wikimedia thumbnail URLs from the preview's path. */
export async function getOpenPlaceLargePhoto(photo: OpenPlacePhoto): Promise<string> {
  let title: string;
  try {
    const path = decodeURIComponent(new URL(photo.photoPageUrl).pathname);
    const suffix = path.split("/wiki/")[1];
    if (!suffix || !/^File:/i.test(suffix) || suffix.length > 250) return photo.imageUrl;
    title = suffix.replace(/_/g, " ");
  } catch { return photo.imageUrl; }
  try {
    const params = new URLSearchParams({
      action: "query", prop: "imageinfo", iiprop: "url", iiurlwidth: "1800",
      titles: title, format: "json", origin: "*",
    });
    const response = await fetchWikimedia(`https://commons.wikimedia.org/w/api.php?${params}`);
    if (!response.ok) return photo.imageUrl;
    const payload = await response.json() as { query?: { pages?: Record<string, {
      imageinfo?: Array<{ thumburl?: string; url?: string }>;
    }> } };
    const info = Object.values(payload.query?.pages ?? {})[0]?.imageinfo?.[0];
    return safePlaceUrl(info?.thumburl || info?.url) || photo.imageUrl;
  } catch { return photo.imageUrl; }
}

type Claims = Record<string, Array<{ mainsnak?: { datavalue?: { value?: unknown } } }> | undefined>;

async function mediaFromClaims(claims: Claims = {}): Promise<Partial<OpenPlaceDetails>> {
  const files = (claims.P18 ?? []).flatMap((claim) => {
    const value = claim.mainsnak?.datavalue?.value;
    return typeof value === "string" && value.length < 250 && !value.includes("|") ? [`File:${value}`] : [];
  });
  const category = claims.P373?.[0]?.mainsnak?.datavalue?.value;
  const commonsCategory = typeof category === "string" && category.length < 250 && !category.includes("|")
    ? `Category:${category}` : undefined;
  // The verified entity supplies the category; never search arbitrary image keywords.
  let photos: OpenPlacePhoto[] = [];
  try { photos = await commonsPhotos(files); } catch { /* Keep the entity when Commons is unavailable. */ }
  if (photos.length < MAX_PHOTOS && commonsCategory) {
    try { photos = uniquePhotos(rankCommonsPhotos([...photos, ...await commonsPhotos([], commonsCategory)])); }
    catch { /* Keep the credited photos already retrieved. */ }
  }
  return { ...photoFields(photos), ...(commonsCategory ? { commonsCategory } : {}) };
}

async function wikidataMedia(qid: string): Promise<Partial<OpenPlaceDetails>> {
  if (!/^Q[1-9]\d{0,11}$/.test(qid)) return {};
  const params = new URLSearchParams({
    action: "wbgetentities", ids: qid, props: "claims", format: "json", origin: "*",
  });
  const response = await fetchWikimedia(`https://www.wikidata.org/w/api.php?${params}`);
  if (!response.ok) return {};
  const payload = await response.json() as { entities?: Record<string, { claims?: Claims }> };
  return mediaFromClaims(payload.entities?.[qid]?.claims);
}

function distanceMeters(a: MapPlaceLocation, b: { latitude: number; longitude: number }): number {
  const rad = Math.PI / 180;
  const deltaLat = (b.latitude - a.latitude) * rad;
  const deltaLng = (b.longitude - a.longitude) * rad;
  const h = Math.sin(deltaLat / 2) ** 2 +
    Math.cos(a.latitude * rad) * Math.cos(b.latitude * rad) * Math.sin(deltaLng / 2) ** 2;
  return 12742000 * Math.asin(Math.min(1, Math.sqrt(h)));
}

type PlaceCandidate = { id: string; label: string; description?: string; match?: { text?: string } };

function candidateMatches(name: string, candidate: PlaceCandidate, nearby = false): boolean {
  const expected = normalizedName(name);
  return [candidate.label, candidate.match?.text].some((label) => {
    if (!label) return false;
    const title = normalizedName(label.replace(/\s*\([^)]*\)\s*$/, "").split(",")[0]!);
    return title === expected || title.startsWith(expected + " and ") ||
      (nearby && /^(reservoir|lake|pond|woods|meadow|mall)$/.test(expected) && title.endsWith(" " + expected));
  });
}

async function nearbyCandidates(point: MapPlaceLocation, names: string[]): Promise<PlaceCandidate[]> {
  const params = new URLSearchParams({
    action: "query", generator: "geosearch", ggscoord: `${point.latitude}|${point.longitude}`,
    ggsradius: "1000", ggslimit: "50", prop: "pageprops", ppprop: "wikibase_item", format: "json", origin: "*",
  });
  const response = await fetchWikimedia(`https://en.wikipedia.org/w/api.php?${params}`);
  if (!response.ok) return [];
  const payload = await response.json() as { query?: { pages?: Record<string, {
    title?: string; pageprops?: { wikibase_item?: string };
  }> } };
  return Object.values(payload.query?.pages ?? {}).flatMap((page) => {
    const id = page.pageprops?.wikibase_item;
    if (!id || !/^Q[1-9]\d{0,11}$/.test(id) || !page.title) return [];
    const candidate = { id, label: page.title };
    return names.some((name) => candidateMatches(name, candidate, true)) ? [candidate] : [];
  }).slice(0, 6);
}

/** A name/alias AND verified coordinates are required, even for nearby search. */
async function resolveCandidates(point: MapPlaceLocation, candidates: PlaceCandidate[]): Promise<OpenPlaceDetails | null> {
  if (!candidates.length) return null;
  const params = new URLSearchParams({
    action: "wbgetentities", ids: candidates.map((item) => item.id).join("|"),
    props: "claims|descriptions|sitelinks", languages: "en", sitefilter: "enwiki", format: "json", origin: "*",
  });
  const response = await fetchWikimedia(`https://www.wikidata.org/w/api.php?${params}`);
  if (!response.ok) return null;
  const payload = await response.json() as { entities?: Record<string, {
    claims?: Claims; descriptions?: { en?: { value?: string } };
    sitelinks?: { enwiki?: { title?: string } };
  }> };
  const matches = candidates.flatMap((candidate) => {
    const entity = payload.entities?.[candidate.id];
    const coordinates = entity?.claims?.P625?.[0]?.mainsnak?.datavalue?.value as
      { latitude?: number; longitude?: number; globe?: string } | undefined;
    if (!coordinates || !Number.isFinite(coordinates.latitude) || !Number.isFinite(coordinates.longitude) ||
        Math.abs(coordinates.latitude!) > 90 || Math.abs(coordinates.longitude!) > 180 ||
        (coordinates.globe && coordinates.globe !== "http://www.wikidata.org/entity/Q2")) return [];
    const description = candidate.description ?? entity?.descriptions?.en?.value;
    const largeFeature = /\b(reservoir|lake|park|garden|forest|woods|meadow|island|beach|river|mountain)\b/i
      .test(description ?? "");
    const distance = distanceMeters(point, { latitude: coordinates.latitude!, longitude: coordinates.longitude! });
    if (distance > (largeFeature ? 1000 : 250)) return [];
    return [{ candidate, claims: entity?.claims, description, distance,
      wikipediaTitle: entity?.sitelinks?.enwiki?.title }];
  }).sort((a, b) => a.distance - b.distance);
  // Two equally plausible nearby entities are not a reliable identification.
  if (!matches.length || (matches[1] && matches[1].distance - matches[0]!.distance < 50)) return null;
  const match = matches[0]!;
  return {
    ...await mediaFromClaims(match.claims),
    ...(match.description ? { description: match.description.slice(0, 180),
      descriptionSource: "Wikidata" as const } : {}),
    ...(match.wikipediaTitle && match.wikipediaTitle.length < 200
      ? { wikipediaTitle: match.wikipediaTitle,
          wikipediaUrl: `https://en.wikipedia.org/wiki/${encodeURIComponent(match.wikipediaTitle.replace(/ /g, "_"))}` }
      : {}),
    wikidataUrl: `https://www.wikidata.org/wiki/${match.candidate.id}`,
  };
}

/** A verified Wikidata ID supplies the exact Wikipedia article title.
 * No free-text web search or nearest-page guess is used for descriptions. */
export async function getWikipediaPlaceSummary(title: string): Promise<string | undefined> {
  if (!title || title.length > 200 || /[|#\n\r]/.test(title)) return undefined;
  const params = new URLSearchParams({
    action: "query", prop: "extracts", exintro: "1", explaintext: "1",
    redirects: "1", titles: title, format: "json", origin: "*",
  });
  try {
    const response = await fetchWikimedia(`https://en.wikipedia.org/w/api.php?${params}`);
    if (!response.ok) return undefined;
    const payload = await response.json() as { query?: { pages?: Record<string, { extract?: string }> } };
    const extract = Object.values(payload.query?.pages ?? {})[0]?.extract?.replace(/\s+/g, " ").trim();
    if (!extract || extract.length < 45) return undefined;
    const sentences = extract.match(/[^.!?]+[.!?]+(?:\s|$)/g)?.slice(0, 3).join(" ").trim() ?? extract;
    return sentences.slice(0, 480).trim();
  } catch { return undefined; }
}

async function wikidataPlace(point: MapPlaceLocation): Promise<OpenPlaceDetails | null> {
  if (!Number.isFinite(point.latitude) || !Number.isFinite(point.longitude) ||
      Math.abs(point.latitude) > 90 || Math.abs(point.longitude) > 180) return null;
  const names = lookupNames(point.label);
  let incomplete = false;
  for (const name of names) {
    try {
      const params = new URLSearchParams({
        action: "wbsearchentities", search: name, language: "en", limit: "6", format: "json", origin: "*",
      });
      const response = await fetchWikimedia(`https://www.wikidata.org/w/api.php?${params}`);
      if (!response.ok) continue;
      const payload = await response.json() as { search?: PlaceCandidate[] };
      const candidates = (payload.search ?? []).filter((candidate) =>
        /^Q[1-9]\d{0,11}$/.test(candidate.id) && candidateMatches(name, candidate));
      const match = await resolveCandidates(point, candidates);
      if (match) return match;
    } catch { incomplete = true; }
  }
  if (!names.length) return null;
  const nearby = await resolveCandidates(point, await nearbyCandidates(point, names));
  if (nearby || !incomplete) return nearby;
  throw new Error("Place lookup was incomplete");
}

async function fetchOSMPlace(point: MapPlaceLocation, verifiedWikidataId?: string,
  nativeMediaAvailable = false): Promise<OpenPlaceDetails | null> {
  if (!Number.isFinite(point.latitude) || !Number.isFinite(point.longitude)) return null;
  // Small, bounded lookup around one explicitly selected named place. No
  // viewport scans, autocompletion, or bulk requests for all map markers.
  const query = `[out:json][timeout:10];nwr(around:120,${point.latitude},${point.longitude})["name"];out center 40;`;
  const params = new URLSearchParams({ data: query });
  const response = await fetch(`${OVERPASS_URL}?${params}`, { signal: AbortSignal.timeout(5000) });
  if (!response.ok) return null;
  const payload = await response.json() as { elements?: OSMElement[] };
  const elements = Array.isArray(payload.elements) ? payload.elements : [];
  // Prefer an OSM feature explicitly linked to the verified Wikidata entity.
  // Never combine a conflicting OSM wikidata= tag with verified Wikimedia media.
  const identityMatch = verifiedWikidataId && elements.find((element) =>
    ["node", "way", "relation"].includes(element.type) && Number.isSafeInteger(element.id) &&
    element.id > 0 && element.tags?.wikidata?.split(";").includes(verifiedWikidataId));
  const match = identityMatch ?? matchOpenStreetMapPlace(point.label,
    elements.filter((element) => !verifiedWikidataId ||
      !element.tags?.wikidata || element.tags.wikidata.split(";").includes(verifiedWikidataId)));
  if (!match) return null;
  const details = detailsFromOSM(match);
  const tags = match.tags ?? {};
  // Native Code Dweller shares one paced Wikimedia service across map
  // previews and agent tools. Do not independently query the same Wikidata
  // ID / Commons photos from the WebView when native lookup owns that work.
  if (nativeMediaAvailable) return details;
  try {
    Object.assign(details, await wikidataMedia(tags.wikidata ?? ""));
    if (tags.wikimedia_commons?.startsWith("Category:")) details.commonsCategory = tags.wikimedia_commons;
    if (tags.wikimedia_commons?.startsWith("File:")) {
      const photos = await commonsPhotos([tags.wikimedia_commons]);
      Object.assign(details, photoFields(uniquePhotos([...photos, ...details.photos ?? []])));
    }
  } catch { /* Photo enrichment is optional, never block OSM data. */ }
  return details;
}

/** The same native Wikimedia service is exposed as the agent's
 * place_media_lookup tool. In a browser-only preview we retain the existing
 * JavaScript free-source path rather than requiring a Tauri host. */
async function nativePlaceMedia(point: MapPlaceLocation): Promise<OpenPlaceDetails | null> {
  if (!isTauri()) return null;
  for (const label of lookupNames(point.label)) {
    const result = await invoke<OpenPlaceDetails | null>("place_media_lookup", {
      label, latitude: point.latitude, longitude: point.longitude,
    });
    if (!result) continue;
    if (!Array.isArray(result.photos) && result.status !== "rate_limited" && result.status !== "partial") return null;
    const photos = (Array.isArray(result.photos) ? result.photos : []).filter((photo) =>
      safePlaceUrl(photo.imageUrl) && safePlaceUrl(photo.photoPageUrl) &&
      typeof photo.photoCredit === "string" && photo.photoCredit.trim());
    return { ...result, photos, ...photoFields(photos) };
  }
  return null;
}

/** Public Wikimedia previews are fetched at low concurrency when a map opens.
 * No Overpass queries are made for markers the user has not selected. */
export function getCachedOpenPlacePreview(point: MapPlaceLocation): OpenPlaceDetails | null {
  const key = placeKey(point);
  const cached = previewCache.get(key);
  if (cached && cached.until > Date.now() && cached.result) return cached.result;
  const persisted = readPersistedPlaceMedia(key);
  if (persisted?.status === "ok") {
    previewCache.set(key, { result: persisted, until: Date.now() + SUCCESS_TTL_MS });
  }
  return persisted;
}

export function getOpenPlacePreview(point: MapPlaceLocation, refresh = false): Promise<OpenPlaceDetails | null> {
  const key = placeKey(point);
  const memory = previewCache.get(key);
  if (!refresh && memory && memory.until > Date.now()) return Promise.resolve(memory.result);
  const saved = refresh ? null : getCachedOpenPlacePreview(point);
  if (saved && (!saved.status || saved.status === "ok")) return Promise.resolve(saved);
  const pending = previewInflight.get(key);
  if (pending) return pending;
  const promise = (isTauri() ? nativePlaceMedia(point) : wikidataPlace(point)).then((result) => {
    const previous = getCachedOpenPlacePreview(point);
    // Refreshes can return no category gallery even after a previously
    // verified lookup succeeded. Preserve sourced media only for the same
    // identity; never carry a different Wikidata entity's photos forward.
    const previousId = previous?.verifiedLocation?.wikidataId || previous?.wikidataUrl;
    const currentId = result?.verifiedLocation?.wikidataId || result?.wikidataUrl;
    const sameIdentity = !previousId || !currentId || previousId === currentId;
    const merged = result && previous && sameIdentity
      ? { ...previous, ...result,
        description: result.description || previous.description,
        photos: result.photos?.length ? result.photos : previous.photos,
        ...photoFields(result.photos?.length ? result.photos : previous.photos ?? []),
        verifiedLocation: result.verifiedLocation || previous.verifiedLocation,
      } : result;
    if (merged) savePersistedPlaceMedia(key, merged);
    if (Date.now() >= wikimediaRetryAt && (!merged?.status || merged.status === "ok")) {
      previewCache.set(key, { result: merged, until: Date.now() + (merged?.photos?.length ? SUCCESS_TTL_MS : EMPTY_TTL_MS) });
    }
    return merged;
  }).catch(() => {
    if (Date.now() < wikimediaRetryAt) {
      return { status: "rate_limited" as const,
        retryAfterSeconds: Math.ceil((wikimediaRetryAt - Date.now()) / 1000) };
    }
    return getCachedOpenPlacePreview(point);
  });
  previewInflight.set(key, promise);
  void promise.finally(() => previewInflight.delete(key));
  return promise;
}

/** One concurrent public Overpass request per map session, with a 1.5s
 * minimum gap. Cache and deduplicate repeated clicks across map viewers. */
export function getOpenPlaceDetails(point: MapPlaceLocation): Promise<OpenPlaceDetails | null> {
  const key = placeKey(point);
  const saved = cache.get(key);
  if (saved && saved.until > Date.now()) return Promise.resolve(saved.result);
  const pending = inflight.get(key);
  if (pending) return pending;
  const run = queryQueue.catch(() => {}).then(async () => {
    const gap = 1500 - (Date.now() - lastQueryStart);
    if (gap > 0) await new Promise<void>((resolve) => setTimeout(resolve, gap));
    lastQueryStart = Date.now();
    try {
      // Start independently: an overloaded Overpass host must never delay
      // Wikidata/Commons. All failed or unmatched sources remain optional.
      const [osm, wiki] = await Promise.allSettled([
        fetchOSMPlace(point, undefined, isTauri()), getOpenPlacePreview(point),
      ]);
      const wikiDetails = wiki.status === "fulfilled" ? wiki.value : null;
      let osmDetails = osm.status === "fulfilled" ? osm.value : null;
      // Only a materially misplaced landmark needs another OSM query. Do not
      // let an unrelated OSM match near the model's erroneous pin survive.
      const verified = verifiedMapLocation(point, wikiDetails);
      if (verified && verified.distanceMeters > 120) {
        const osmPoint = { ...point, latitude: verified.latitude, longitude: verified.longitude };
        osmDetails = null;
        try { osmDetails = await fetchOSMPlace(osmPoint,
          wikiDetails?.verifiedLocation?.wikidataId, isTauri()); } catch { /* Optional source. */ }
      }
      const nativeDetails = isTauri() ? wikiDetails : null;
      let result: OpenPlaceDetails | null = osmDetails && wikiDetails
        ? { ...wikiDetails, ...osmDetails,
            description: osmDetails.description || wikiDetails.description,
            descriptionSource: osmDetails.description ? "OpenStreetMap" : wikiDetails.descriptionSource,
            imageUrl: osmDetails.imageUrl || wikiDetails.imageUrl,
            photoPageUrl: osmDetails.imageUrl ? osmDetails.photoPageUrl : wikiDetails.photoPageUrl,
            photoCredit: osmDetails.imageUrl ? osmDetails.photoCredit : wikiDetails.photoCredit,
            ...photoFields(uniquePhotos(rankCommonsPhotos([...(osmDetails.photos ?? []), ...(wikiDetails.photos ?? [])]))) }
        : osmDetails ?? (wikiDetails ? { ...wikiDetails } : null);
      if (nativeDetails) {
        const photos = uniquePhotos(rankCommonsPhotos([
          ...(nativeDetails.photos ?? []), ...(result?.photos ?? []),
        ]));
        result = { ...(result ?? {}), ...nativeDetails, ...photoFields(photos),
          description: nativeDetails.description || result?.description,
          descriptionSource: nativeDetails.description
            ? nativeDetails.descriptionSource : result?.descriptionSource,
          wikipediaTitle: nativeDetails.wikipediaTitle || result?.wikipediaTitle,
          wikipediaUrl: nativeDetails.wikipediaUrl || result?.wikipediaUrl,
          category: result?.category ?? nativeDetails.category,
          address: result?.address ?? nativeDetails.address,
          openingHours: result?.openingHours ?? nativeDetails.openingHours,
          phone: result?.phone ?? nativeDetails.phone,
        };
      }
      // The native shared service already queried its Commons category.
      // Do not repeat that lookup from the renderer when it succeeded.
      if (!nativeDetails && result?.commonsCategory && (result.photos?.length ?? 0) < MAX_PHOTOS) {
        try {
          const photos = await commonsPhotos([], result.commonsCategory);
          Object.assign(result, photoFields(uniquePhotos(rankCommonsPhotos([...(result.photos ?? []), ...photos]))));
        } catch { /* Keep the preview and text when the gallery cannot load. */ }
      }
      // Wikipedia is descriptive context, not a prerequisite for photos or
      // identity matching. A failed summary request retains Wikidata/OSM.
      if (!nativeDetails && result?.wikipediaTitle && result.descriptionSource !== "Wikipedia") {
        const summary = await getWikipediaPlaceSummary(result.wikipediaTitle);
        if (summary) {
          result.description = summary;
          result.descriptionSource = "Wikipedia";
        }
      }
      if (result && Date.now() >= wikimediaRetryAt && (!result.status || result.status === "ok")) {
        cache.set(key, { result, until: Date.now() + (result.photos?.length ? SUCCESS_TTL_MS : EMPTY_TTL_MS) });
      }
      return result;
    } catch {
      return null;
    }
  });
  queryQueue = run;
  inflight.set(key, run);
  void run.finally(() => inflight.delete(key));
  return run;
}
