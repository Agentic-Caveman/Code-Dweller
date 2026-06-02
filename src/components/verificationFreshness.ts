export function parseVerificationTimestamp(timestamp?: string | null): number {
  if (!timestamp) return Number.NaN;
  const parsed = Date.parse(timestamp);
  if (Number.isFinite(parsed)) return parsed;
  const normalized = timestamp.replace(/(\.\d{3})\d+([+-]\d{2}:\d{2}|Z)$/u, "$1$2");
  return Date.parse(normalized);
}

export function isFreshVerificationTimestamp(timestamp: string | null | undefined, maxAgeMs: number): boolean {
  const parsed = parseVerificationTimestamp(timestamp);
  return Number.isFinite(parsed) && Date.now() - parsed < maxAgeMs;
}
