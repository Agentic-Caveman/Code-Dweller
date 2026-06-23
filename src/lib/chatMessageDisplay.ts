export const USER_MESSAGE_COLLAPSE_THRESHOLD = 300;

export function userMessageDisplay(
  content: string,
  expanded: boolean,
): { text: string; collapsible: boolean; collapsed: boolean } {
  const collapsible = content.length > USER_MESSAGE_COLLAPSE_THRESHOLD;
  const collapsed = collapsible && !expanded;
  return {
    text: collapsed
      ? content.slice(0, USER_MESSAGE_COLLAPSE_THRESHOLD).trimEnd()
      : content,
    collapsible,
    collapsed,
  };
}
