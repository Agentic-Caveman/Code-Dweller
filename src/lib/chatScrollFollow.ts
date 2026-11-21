/** The browser may recalculate offscreen message heights after a jump.
 * Reaffirm bottom-follow only while the user still owns that intent; never
 * overwrite a deliberate scroll-away or the new-message top anchor. */
export function followChatBottomAfterLayout(
  timeline: Pick<HTMLElement, "scrollTop" | "scrollHeight" | "clientHeight">,
  state: { stickToBottom: boolean; pendingMessageAnchor: boolean; userScrollPending: boolean },
): boolean {
  if (!state.stickToBottom || state.pendingMessageAnchor || state.userScrollPending) return false;
  if (timeline.scrollHeight - timeline.scrollTop - timeline.clientHeight <= 1) return false;
  timeline.scrollTop = timeline.scrollHeight;
  return true;
}
