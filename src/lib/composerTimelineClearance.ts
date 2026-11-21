/** Bottom clearance for chat when composer-owned content extends above it. */
export function composerTimelineClearance(
  surfaceBottom: number,
  goalTop: number | null,
  attachmentsTop: number | null,
): number | null {
  const visibleTops = [goalTop, attachmentsTop].filter((top): top is number => top !== null);
  if (visibleTops.length === 0) return null;
  return Math.max(0, Math.ceil(surfaceBottom - Math.min(...visibleTops) + 8));
}
