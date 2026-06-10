export type ToolsDrawerAction =
  | "taskBoard"
  | "agentViewport"
  | "codeViewport"
  | "projectRoot"
  | "console"
  | "sessions";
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
      action: "taskBoard",
      title: "Task Board",
      meta: "agentic queue · phases · pulse runs",
      keyHint: shortcutsWired ? "Ctrl+B" : null,
      tone: "blue",
    },
    {
      action: "agentViewport",
      title: "Agentic Viewport",
      meta: "task status · tools · reasoning",
      keyHint: shortcutsWired ? "Ctrl+\\" : null,
      tone: "cyan",
    },
    {
      action: "codeViewport",
      title: "Code Viewport",
      meta: "live diff · preview · logs",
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
      tone: "cyan",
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
