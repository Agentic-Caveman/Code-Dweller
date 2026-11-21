import type { OpenPlaceDetails, OpenPlacePhoto } from "./cavemanPlaceData";

// Persist sourced metadata, not user-authored OpenUI. The image URLs point to
// Wikimedia's normal public thumbnails; this does not save image bytes.
const STORAGE_KEY = "cd_verified_place_media_v1";
const RETENTION_MS = 30 * 24 * 60 * 60 * 1000;
const MAX_RECORDS = 160;

type Saved = { updatedAt: number; details: OpenPlaceDetails };

function safeLink(url: unknown): string | undefined {
  if (typeof url !== "string" || url.length > 2048) return undefined;
  try {
    const parsed = new URL(url);
    return parsed.protocol === "https:" ? parsed.toString() : undefined;
  } catch { return undefined; }
}

function cleanPhoto(photo: OpenPlacePhoto): OpenPlacePhoto | null {
  const imageUrl = safeLink(photo?.imageUrl);
  const photoPageUrl = safeLink(photo?.photoPageUrl);
  if (!imageUrl || !photoPageUrl || typeof photo.photoCredit !== "string") return null;
  const photoCredit = photo.photoCredit.trim().slice(0, 200);
  return photoCredit ? { imageUrl, photoPageUrl, photoCredit } : null;
}

function cleanDetails(value: OpenPlaceDetails): OpenPlaceDetails | null {
  if (!value || typeof value !== "object") return null;
  const photos = (Array.isArray(value.photos) ? value.photos : [])
    .flatMap((photo) => { const result = cleanPhoto(photo); return result ? [result] : []; })
    .slice(0, 8);
  const description = typeof value.description === "string" ? value.description.trim().slice(0, 1600) : "";
  if (!description && !photos.length) return null;
  const loc = value.verifiedLocation;
  const verifiedLocation = loc && loc.source === "Wikidata" && /^Q[1-9]\d{0,11}$/.test(loc.wikidataId) &&
    Number.isFinite(loc.latitude) && Number.isFinite(loc.longitude) &&
    Math.abs(loc.latitude) <= 90 && Math.abs(loc.longitude) <= 180 ? loc : undefined;
  const status = value.status === "rate_limited" || value.status === "partial"
    ? value.status : "ok";
  return {
    status,
    ...(description ? { description } : {}),
    ...(value.descriptionSource === "Wikipedia" || value.descriptionSource === "Wikidata" ||
      value.descriptionSource === "OpenStreetMap" ? { descriptionSource: value.descriptionSource } : {}),
    ...(photos.length ? {
      photos, imageUrl: photos[0]!.imageUrl, photoPageUrl: photos[0]!.photoPageUrl,
      photoCredit: photos[0]!.photoCredit,
    } : {}),
    ...(verifiedLocation ? { verifiedLocation } : {}),
    ...(typeof value.wikipediaTitle === "string" ? { wikipediaTitle: value.wikipediaTitle.slice(0, 200) } : {}),
    ...(safeLink(value.wikipediaUrl) ? { wikipediaUrl: safeLink(value.wikipediaUrl) } : {}),
    ...(safeLink(value.wikidataUrl) ? { wikidataUrl: safeLink(value.wikidataUrl) } : {}),
  };
}

function readAll(): Record<string, Saved> {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const now = Date.now();
    return Object.fromEntries(Object.entries(parsed).filter(([, entry]) => {
      const item = entry as Saved;
      return item && Number.isFinite(item.updatedAt) && item.updatedAt <= now &&
        item.updatedAt > now - RETENTION_MS && cleanDetails(item.details) !== null;
    })) as Record<string, Saved>;
  } catch { return {}; } // Browser-only environments may not expose storage.
}

export function readPersistedPlaceMedia(key: string): OpenPlaceDetails | null {
  return cleanDetails(readAll()[key]?.details as OpenPlaceDetails);
}

export function savePersistedPlaceMedia(key: string, details: OpenPlaceDetails): void {
  const cleaned = cleanDetails(details);
  if (!cleaned) return;
  try {
    const records = readAll();
    const existing = cleanDetails(records[key]?.details as OpenPlaceDetails);
    const previousId = existing?.verifiedLocation?.wikidataId || existing?.wikidataUrl;
    const updatedId = cleaned.verifiedLocation?.wikidataId || cleaned.wikidataUrl;
    const sameIdentity = !previousId || !updatedId || previousId === updatedId;
    // A throttled refresh must never erase already verified photographs or
    // descriptions. Keep the richer data and retry status separately.
    const merged = existing && sameIdentity ? cleanDetails({
      ...existing, ...cleaned,
      description: cleaned.description || existing.description,
      descriptionSource: cleaned.description ? cleaned.descriptionSource : existing.descriptionSource,
      photos: cleaned.photos?.length ? cleaned.photos : existing.photos,
      verifiedLocation: cleaned.verifiedLocation || existing.verifiedLocation,
    }) : cleaned;
    if (!merged) return;
    records[key] = { updatedAt: Date.now(), details: merged };
    const trimmed = Object.entries(records)
      .sort((a, b) => b[1].updatedAt - a[1].updatedAt)
      .slice(0, MAX_RECORDS);
    localStorage.setItem(STORAGE_KEY, JSON.stringify(Object.fromEntries(trimmed)));
  } catch { /* Storage quota/disabled: keep in-memory previews working. */ }
}
