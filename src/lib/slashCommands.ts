import { slashCompact } from "../ipc/slash";
import type { CompactRunResult } from "../ipc/compact";

export type SlashCommandName = "help" | "new" | "compact" | "model" | "interrupt";

export interface SlashCommandDefinition {
  name: SlashCommandName | "compact-with-details";
  description: string;
  displayName?: string;
  fillInput?: string;
}

export interface SlashCommandContext {
  startNewSession: () => Promise<void>;
  openModelCenter: () => void;
  interrupt: () => Promise<boolean>;
  insertAssistantMessage: (content: string) => string;
  runCompact: (trigger: "manual", directive: string) => Promise<CompactRunResult>;
}

export interface SlashDispatchResult {
  handled: boolean;
  keepInput: boolean;
  commandName?: SlashCommandName;
  compactTriggered?: boolean;
}

export const SLASH_COMMANDS: SlashCommandDefinition[] = [
  {
    name: "help",
    description: "List available commands",
  },
  {
    name: "new",
    description: "Start a fresh session",
  },
  {
    name: "compact",
    description: "Trigger manual session compaction",
  },
  {
    name: "compact-with-details",
    displayName: "compact [details]",
    description: "Trigger compaction with details to preserve",
    fillInput: "/compact ",
  },
  {
    name: "model",
    description: "Open Model Control Center",
  },
  {
    name: "interrupt",
    description: "Stop active generation",
  },
];

export function filterSlashCommands(prefix: string): SlashCommandDefinition[] {
  const normalized = prefix.trim().replace(/^\//, "").toLowerCase();
  return SLASH_COMMANDS.filter((command) => {
    const label = command.displayName ?? command.name;
    return label.toLowerCase().startsWith(normalized) || command.name.startsWith(normalized);
  });
}

export function parseSlashInput(input: string): { name: string; args: string[] } | null {
  const trimmed = input.trim();
  if (!trimmed.startsWith("/")) return null;
  const parts = trimmed.slice(1).split(/\s+/).filter(Boolean);
  if (!parts.length) return null;
  return {
    name: parts[0].toLowerCase(),
    args: parts.slice(1),
  };
}

export function slashHelpText(): string {
  const commands = SLASH_COMMANDS.filter((command) => !command.fillInput)
    .map((command) => `**/${command.name}** — ${command.description}`)
    .join("\n");
  return `**Available commands**\n\n${commands}`;
}

export async function dispatchSlashCommand(
  input: string,
  context: SlashCommandContext,
): Promise<SlashDispatchResult> {
  const parsed = parseSlashInput(input);
  if (!parsed) return { handled: false, keepInput: false };

  switch (parsed.name) {
    case "help":
      context.insertAssistantMessage(slashHelpText());
      return { handled: true, keepInput: false, commandName: "help" };
    case "new":
      await context.startNewSession();
      return { handled: true, keepInput: false, commandName: "new" };
    case "compact": {
      const directive = parsed.args.join(" ").trim();
      const result = await slashCompact(directive);
      await context.runCompact("manual", directive);
      return {
        handled: true,
        keepInput: false,
        commandName: "compact",
        compactTriggered: result.compactFired,
      };
    }
    case "model":
      context.openModelCenter();
      return { handled: true, keepInput: false, commandName: "model" };
    case "interrupt": {
      const stopped = await context.interrupt();
      context.insertAssistantMessage(stopped ? "Interrupted active generation." : "No active generation to interrupt.");
      return { handled: true, keepInput: false, commandName: "interrupt" };
    }
    default:
      return { handled: false, keepInput: false };
  }
}
