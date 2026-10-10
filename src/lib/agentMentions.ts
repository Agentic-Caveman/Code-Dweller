export interface MentionAgent {
  sessionId: string;
  displayName: string;
}

export interface ActiveAgentMention {
  start: number;
  end: number;
  label: string;
  target: MentionAgent | null;
}

export function activeAgentMention(text: string, caret: number, agents: MentionAgent[], agentName: string): ActiveAgentMention | null {
  const before = text.slice(0, caret);
  const start = before.lastIndexOf("@");
  if (start < 0 || (start > 0 && !/\s/.test(before[start - 1]))) return null;
  const query = before.slice(start + 1);
  if (/[\r\n]/.test(query)) return null;
  const names = [...new Set([...agents.map((agent) => agent.displayName.replace(/\s+\d+$/, "")), agentName])]
    .filter(Boolean).sort((a, b) => b.length - a.length);
  const folded = query.toLowerCase();
  const name = query === "" ? agentName : names.find((name) => name.toLowerCase().startsWith(folded)
    || (folded.startsWith(`${name.toLowerCase()} `) && /^\d*$/.test(query.slice(name.length + 1))));
  if (!name) return null;
  const matches = agents.filter((agent) => /\s+[1-9]\d*$/.test(agent.displayName) && agent.displayName.toLowerCase() === folded);
  return {
    start, end: caret,
    label: /\s+\d+$/.test(query) ? `@${matches[0]?.displayName ?? query}` : `@${name} N`,
    target: matches.length === 1 && (caret === text.length || /[\s.,!?;:)\]}]/.test(text[caret])) ? matches[0] : null,
  };
}

export function agentMentionSpans(text: string, agents: MentionAgent[]): Array<{ start: number; end: number; agent: MentionAgent }> {
  const spans: Array<{ start: number; end: number; agent: MentionAgent }> = [];
  for (const match of text.matchAll(/(^|\s)@/g)) {
    const start = match.index + match[1].length;
    const tail = text.slice(start + 1).toLowerCase();
    const candidates = agents.filter((agent) => {
      const handle = agent.displayName.toLowerCase();
      if (!/\s+[1-9]\d*$/.test(handle) || !tail.startsWith(handle)) return false;
      const next = tail[handle.length];
      if (next && !/[\s.,!?;:)\]}]/.test(next)) return false;
      // Keep a shorter numeric handle editable while a longer one can still
      // be typed. Tab appends a separator and commits the exact shorter handle.
      return next !== undefined || !agents.some((other) => other.displayName.toLowerCase() !== handle
        && other.displayName.toLowerCase().startsWith(handle));
    });
    if (candidates.length === 1) {
      spans.push({ start, end: start + 1 + candidates[0].displayName.length, agent: candidates[0] });
    }
  }
  return spans;
}
