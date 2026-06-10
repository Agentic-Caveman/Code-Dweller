export type ToolsDrawerAction = "viewport" | "taskBoard" | "console" | "projectRoot" | "sessions";
export type ToolsDrawerTone = "gold" | "blue" | "cyan" | "muted";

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
      action: "viewport",
      title: "Viewport",
      meta: "live diff · preview · logs",
      keyHint: shortcutsWired ? "Ctrl+\\" : null,
      tone: "gold",
    },
    {
      action: "taskBoard",
      title: "Task Board",
      meta: "agentic queue · phases · pulse runs",
      keyHint: shortcutsWired ? "Ctrl+B" : null,
      tone: "blue",
    },
    {
      action: "console",
      title: "Terminal",
      meta: "shell · project workspace",
      keyHint: shortcutsWired ? "Ctrl+`" : null,
      tone: "cyan",
    },
    {
      action: "projectRoot",
      title: "Project Root",
      meta: "workspace tree · file diffs",
      keyHint: null,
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
