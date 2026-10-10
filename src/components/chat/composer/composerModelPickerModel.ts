import type { CanonicalModel } from "../../../models/modelCatalog";

export type PickerModel = CanonicalModel;

export function favoriteModels(models: PickerModel[]): PickerModel[] {
  return sortPickerModels(models.filter((model) => model.favorite), "release");
}

export function orderLocalModels(models: PickerModel[]): PickerModel[] {
  return [...models]
    .filter((model) => model.kind === "local")
    .sort((left, right) => {
      const loaded = Number(right.loadedServerIds.length > 0) - Number(left.loadedServerIds.length > 0);
      if (loaded !== 0) return loaded;
      return left.label.localeCompare(right.label) || left.key.localeCompare(right.key);
    });
}

export type PickerSortMode = "newest" | "alphabetical" | "free" | "price" | "release";

/**
 * The sort control's options. It is offered for OpenRouter only: that is the
 * one list long and heterogeneous enough for the ordering to be a question.
 * Every other list is sorted by release date and has no control.
 */
export const PICKER_SORT_MODES: Array<{ value: PickerSortMode; label: string }> = [
  { value: "newest", label: "Newest" },
  { value: "alphabetical", label: "A–Z" },
  { value: "free", label: "Free" },
  { value: "price", label: "Price" },
  { value: "release", label: "Release" },
];

/** The provider whose list is long enough to warrant choosing an ordering. */
export const SORTABLE_PROVIDER_ID = "openrouter";

const byLabel = (left: PickerModel, right: PickerModel) =>
  left.label.localeCompare(right.label) || left.key.localeCompare(right.key);

/**
 * What a model costs to run once, for ordering purposes: one input token plus
 * one output token. Not a real cost model -- it exists to rank a list, and any
 * weighting of the two would be a guess about the caller's traffic.
 *
 * `null` means the provider published no pricing, which is not the same as
 * free and must not sort as cheapest.
 */
/** Best available release or creation date for ordering provider models. */
function releaseDate(model: PickerModel): number | null {
  return model.declaredReleaseAt ?? null;
}

/**
 * Newest first, with undated rows last.
 *
 * Undated means the date is unknown, not old, so those rows go after every
 * dated one and order by name among themselves rather than sinking to the
 * bottom via a zero that would read as 1970.
 */
function byDate(
  leftDate: number | null,
  rightDate: number | null,
  left: PickerModel,
  right: PickerModel,
): number {
  if (leftDate === null || rightDate === null) {
    if (leftDate !== rightDate) return leftDate === null ? 1 : -1;
    return byLabel(left, right);
  }
  return rightDate - leftDate || byLabel(left, right);
}

function priceRank(model: PickerModel): number | null {
  if (model.isFree) return 0;
  const pricing = model.pricing as
    | { inputPerMillion?: number; outputPerMillion?: number }
    | undefined;
  if (!pricing) return null;
  const input = pricing.inputPerMillion;
  const output = pricing.outputPerMillion;
  if (typeof input !== "number" || typeof output !== "number") return null;
  return input + output;
}

/**
 * Order a model list.
 *
 * Every mode falls back to the model name, so the list is total and stable no
 * matter how little metadata a provider published. Models missing the field a
 * mode sorts on go last rather than being dropped: the user asked for an
 * ordering, not a filter.
 */
export function sortPickerModels(models: PickerModel[], mode: PickerSortMode): PickerModel[] {
  const sorted = [...models];
  switch (mode) {
    case "alphabetical":
      return sorted.sort(byLabel);
    case "price":
      return sorted.sort((left, right) => {
        const leftPrice = priceRank(left);
        const rightPrice = priceRank(right);
        if (leftPrice === null || rightPrice === null) {
          if (leftPrice !== rightPrice) return leftPrice === null ? 1 : -1;
          return byLabel(left, right);
        }
        return leftPrice - rightPrice || byLabel(left, right);
      });
    case "free":
      return sorted.sort((left, right) => {
        const leftFree = priceRank(left) === 0;
        const rightFree = priceRank(right) === 0;
        if (leftFree !== rightFree) return leftFree ? -1 : 1;
        return byLabel(left, right);
      });
    case "release":
      // When the lab shipped it, from the declared table.
      return sorted.sort((left, right) => byDate(releaseDate(left), releaseDate(right), left, right));
    case "newest":
    default:
      // When OpenRouter began hosting it. This is the default because it
      // maintains itself: a model OpenRouter adds arrives at the top with no
      // table to update, and one it drops leaves the list entirely.
      return sorted.sort((left, right) =>
        byDate(left.hostedAt ?? null, right.hostedAt ?? null, left, right),
      );
  }
}

export interface FrontierProviderGroup {
  providerId: string;
  providerLabel: string;
  kind: "frontier" | "subscription";
  connected: boolean;
  models: PickerModel[];
}

export function groupFrontierProviders(
  models: PickerModel[],
  sort: PickerSortMode = "newest",
): FrontierProviderGroup[] {
  const groups = new Map<string, FrontierProviderGroup>();
  for (const model of models) {
    if (model.kind !== "frontier" && model.kind !== "subscription") continue;
    const existing = groups.get(model.providerId);
    if (existing) {
      existing.models.push(model);
      existing.connected = existing.connected || model.availability === "available";
      continue;
    }
    groups.set(model.providerId, {
      providerId: model.providerId,
      providerLabel: model.providerLabel,
      kind: model.kind,
      connected: model.availability === "available",
      models: [model],
    });
  }
  return [...groups.values()]
    // Only OpenRouter's list is user-sortable; every other provider is ordered
    // by release date, newest first, with no control to get wrong.
    .map((group) => ({
      ...group,
      models: sortPickerModels(group.models, group.providerId === SORTABLE_PROVIDER_ID ? sort : "release"),
    }))
    .sort((left, right) => left.providerLabel.localeCompare(right.providerLabel));
}

export function filterPickerModels(models: PickerModel[], query: string): PickerModel[] {
  const normalized = query.trim().toLowerCase();
  if (!normalized) return models;
  return models.filter((model) =>
    [model.label, model.modelId, model.providerLabel].some((value) => value.toLowerCase().includes(normalized)),
  );
}
