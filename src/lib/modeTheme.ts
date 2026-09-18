import type { InteractionMode } from "../stores/chatHistoryStore";
import type { Tone } from "../components/ui/tones";

export interface ModeTheme {
  label: string;
  noticeLabel: string;
  description: string;
  openedDetail: string;
  accentVar: string;
  accentRgb: string;
  tone: Tone;
}

export const modeTheme: Record<InteractionMode, ModeTheme> = {
  caveman: {
    label: "Caveman",
    noticeLabel: "CAVEMAN",
    description: "direct chat — replies, simple tools",
    openedDetail: "plain chat surface ready",
    accentVar: "var(--accent-orange)",
    accentRgb: "232, 134, 60",
    tone: "orange",
  },
  agentic: {
    label: "Agentic Caveman",
    noticeLabel: "AGENTIC CAVEMAN",
    description: "workflows for multi-agents and long tool loops",
    // Delegated Subagent sessions use the Workspace surface; no obsolete task
    // panel opens itself any more.
    openedDetail: "multi-agent surface ready",
    accentVar: "var(--accent-blue)",
    accentRgb: "79, 157, 217",
    tone: "blue",
  },
  code: {
    label: "Code Dweller",
    noticeLabel: "CODE DWELLER",
    description: "repo-aware coding agent — diffs, terminal, files",
    openedDetail: "viewport + project root opened",
    accentVar: "var(--accent-gold)",
    accentRgb: "201, 168, 76",
    tone: "gold",
  },
};

export function modeNoticeText(mode: InteractionMode): string {
  const theme = modeTheme[mode];
  return `${theme.noticeLabel} — ${theme.description} · ${theme.openedDetail}`;
}

export function isModeNoticeText(content: string): boolean {
  return /^(?:CAVEMAN|AGENTIC CAVEMAN|CODE DWELLER) — /.test(content.trim());
}
