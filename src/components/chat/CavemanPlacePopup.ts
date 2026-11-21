import { safePlaceUrl, type MapPlaceLocation, type OpenPlaceDetails } from "../../lib/cavemanPlaceData";

/** Shared display fields for the map's compact card and expanded details.
 * No external mapping links: map navigation stays inside dark MapLibre. */
export interface PlaceCardPoint extends MapPlaceLocation {
  category?: string;
  rating?: number;
  imageUrl?: string;
  websiteUrl?: string;
}

export function placePhoneHref(phone: string | undefined): string | undefined {
  if (!phone || !/^[+0-9()\s.\-]+$/.test(phone) || phone.replace(/\D/g, "").length < 7) return undefined;
  return `tel:${phone.replace(/[^\d+]/g, "")}`;
}

export function placeCardFields(point: PlaceCardPoint, details: OpenPlaceDetails | null | undefined) {
  const suppliedImage = safePlaceUrl(point.imageUrl);
  return {
    label: point.label,
    category: point.category || details?.category,
    rating: point.rating,
    imageUrl: suppliedImage || details?.imageUrl || details?.photos?.[0]?.imageUrl,
    photos: details?.photos ?? [],
    websiteUrl: safePlaceUrl(point.websiteUrl) || details?.websiteUrl,
    description: details?.description,
    descriptionSource: details?.descriptionSource,
    wikipediaUrl: details?.wikipediaUrl,
    openingHours: details?.openingHours,
    address: details?.address,
    phone: details?.phone,
    phoneHref: placePhoneHref(details?.phone),
    osmUrl: details?.osmUrl,
    wikidataUrl: details?.wikidataUrl,
    photoPageUrl: suppliedImage ? undefined : details?.photoPageUrl || details?.photos?.[0]?.photoPageUrl,
    photoCredit: suppliedImage ? undefined : details?.photoCredit || details?.photos?.[0]?.photoCredit,
  };
}
