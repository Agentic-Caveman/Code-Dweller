/**
 * Local command notices can be appended after a later message when an active
 * run is reconciled while a slash command awaits its host result. Display the
 * notices at their actual creation time without reordering the ordinary
 * conversation turns (whose stored order is authoritative for model replay).
 *
 * The result is presentation-only; never use it to serialize/model-replay the
 * transcript. Equal timestamps retain the original relative order.
 */
export function positionChatTimelineNotices<T extends { status: string; createdAt: number }>(
  messages: readonly T[],
): T[] {
  if (!messages.some((message) => message.status === "notice")) return [...messages];

  const ordinary = messages.filter((message) => message.status !== "notice");
  const notices = messages
    .map((message, index) => ({ message, index }))
    .filter(({ message }) => message.status === "notice")
    .sort((a, b) => a.message.createdAt - b.message.createdAt || a.index - b.index);

  for (const { message: notice } of notices) {
    // Missing or invalid legacy times cannot be placed reliably; leave those
    // notices at the end rather than inventing an earlier position.
    if (!Number.isFinite(notice.createdAt) || notice.createdAt <= 0) {
      ordinary.push(notice);
      continue;
    }
    const insertion = ordinary.findIndex(
      (message) => Number.isFinite(message.createdAt)
        && message.createdAt > notice.createdAt,
    );
    ordinary.splice(insertion === -1 ? ordinary.length : insertion, 0, notice);
  }
  return ordinary;
}

/** Existing in-memory `/stop` notices predate the shorter confirmation text.
 * Strip only that command's exact legacy wording; leave arbitrary notice
 * content untouched. This is display-only and does not rewrite history. */
export function visibleChatCommandNotice(content: string): string {
  if (!/^Session \S+ stopped\. Cancelled \d+ active request\(s\)\. Unread messages remain queued; nothing will restart automatically\. Use \/resume or send a new message to continue\.$/.test(content)) {
    return content;
  }
  return content.replace(/^Session \S+ stopped\./, "Session stopped.");
}
