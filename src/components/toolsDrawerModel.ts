export type ToolsDrawerAction =
  | "taskBoard"
  | "viewport"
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
      action: "taskBoard",
      title: "Task Board",
      meta: "agentic queue · phases · pulse runs",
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
