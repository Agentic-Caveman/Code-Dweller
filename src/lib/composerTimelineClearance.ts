/** Preserve the normal timeline inset and keep its bottom above the live
 * composer stack (including the goal strip) and any unsent attachments. */
export function composerTimelineClearance(
  surfaceBottom: number,
  composerTop: number,
  attachmentsTop: number | null,
): number {
  const top = Math.min(composerTop, attachmentsTop ?? composerTop);
  return Math.max(164, Math.ceil(surfaceBottom - top + 8));
}
