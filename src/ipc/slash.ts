import { invoke } from "../diagnostics/transitionInstrumentation";

export const SLASH_COMMANDS = {
  compact: "slash_compact",
} as const;

export interface SlashCompactResult {
  compactFired: boolean;
  directive: string;
  timestamp: string;
}



export async function slashCompact(directive: string): Promise<SlashCompactResult> {
  return invoke<SlashCompactResult>(SLASH_COMMANDS.compact, { directive });
}
