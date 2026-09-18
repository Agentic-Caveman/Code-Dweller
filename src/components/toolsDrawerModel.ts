export type ToolsDrawerAction =
  | "agents"
  | "viewport"
  | "browser"
  | "artifacts"
  | "projectRoot"
  | "console"
  | "sessions"
  | "cavePainting";
export type ToolsDrawerTone = "gold" | "blue" | "accent" | "muted";

export interface ToolsDrawerItem {
  action: ToolsDrawerAction;
  title: string;
  meta: string;
  keyHint: string | null;
  tone: ToolsDrawerTone;
}

export function buildToolsDrawerItems(shortcutsWired: boolean): ToolsDrawerItem[] {
  return [
    {
      action: "agents",
      title: "Subagents",
      meta: "durable sessions · transcripts · controls",
      keyHint: shortcutsWired ? "Ctrl+B" : null,
      tone: "blue",
    },
    {
      action: "viewport",
      title: "Viewport",
      meta: "status · diff · code · terminal · browser · reasoning",
      keyHint: shortcutsWired ? "Ctrl+\\" : null,
      tone: "accent",
    },
    {
      action: "browser",
      title: "Browser",
      meta: "tabs · live page · pick elements",
      keyHint: null,
      tone: "blue",
    },
    {
      action: "artifacts",
      title: "Artifacts",
      meta: "plans · summaries · files the agent wrote",
      keyHint: null,
      tone: "gold",
    },
    {
      action: "projectRoot",
      title: "Project Root",
      meta: "workspace tree · file diffs",
      keyHint: null,
      tone: "gold",
    },
    {
      action: "console",
      title: "Terminal",
      meta: "shell · project workspace",
      keyHint: shortcutsWired ? "Ctrl+`" : null,
      tone: "accent",
    },
    {
      action: "cavePainting",
      title: "Cave Painting",
      meta: "draw over the current screen · send or save",
      keyHint: "Ctrl+Alt+P",
      tone: "gold",
    },
    {
      action: "sessions",
      title: "Sessions",
      meta: "recent chats · saved work",
      keyHint: shortcutsWired ? "Ctrl+Shift+S" : null,
      tone: "muted",
    },
  ];
}
