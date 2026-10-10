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
    // Every mode has the full capability set; the description names what the
    // mode puts in front of you, never what it withholds.
    description: "chat — ask, create, explain; outcomes first",
    openedDetail: "context shows up as it happens",
    accentVar: "var(--accent-orange)",
    accentRgb: "232, 134, 60",
    tone: "orange",
  },
  agentic: {
    label: "Agentic Caveman",
    noticeLabel: "AGENTIC CAVEMAN",
    description: "project automation — hand off and supervise work",
    // Delegated Subagent sessions use the Workspace surface; no obsolete task
    // panel opens itself any more.
    openedDetail: "workers and progress promoted",
    accentVar: "var(--accent-blue)",
    accentRgb: "79, 157, 217",
    tone: "blue",
  },
  code: {
    label: "Code Dweller",
    noticeLabel: "CODE DWELLER",
    description: "codebase workflow — diffs, tests, git, terminal",
    // Switching modes opens nothing; code surfaces are promoted, not forced.
    openedDetail: "code surfaces promoted",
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
