export const FAFO_CONFIRMATION_TTL_MS = 90_000;

export function fafoWarningText(agentName = "The agent"): string {
  return [
    `FAFO runs ordinary actions immediately for ${agentName}: no permission prompt and no pre-approval list.`,
    "Protected boundaries still follow your protected-boundary policy, and any attempt to change permission, classifier, or gate authority stays hard-denied.",
    `You are responsible for everything ${agentName} does.`,
  ].join(" ");
}
