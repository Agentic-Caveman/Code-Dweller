/** The source remains attached in full, but a generated summary is the
 * visible result when the user explicitly chose Summarize first. */
export function smartPasteVisiblePreview(attachment: {
  mode: string;
  text: string;
  summary?: string;
}): string {
  return attachment.mode === "summary" && attachment.summary?.trim()
    ? attachment.summary.trim()
    : attachment.text;
}
