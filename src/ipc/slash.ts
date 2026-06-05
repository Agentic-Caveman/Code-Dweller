import { invoke } from "../diagnostics/transitionInstrumentation";

export const SLASH_COMMANDS = {
  compact: "slash_compact",
  recordProbe: "slash_record_probe",
} as const;

export interface SlashCompactResult {
  compactFired: boolean;
  directive: string;
  timestamp: string;
}

export interface SlashProbeSummary {
  chunk: "T-10";
  dataRoot?: string | null;
  allExistingCommandsWork: boolean;
  autocompleteRenders: boolean;
  newStartsFreshSession: boolean;
  newRebasesTokenCounter: boolean;
  compactTriggersCompactSystem: boolean;
  modelOpensModelCenter: boolean;
  interruptDispatches: boolean;
  helpRendersCommandList: boolean;
  zeroWindowBridgeCalls: boolean;
  typedCommandsOnly: boolean;
  timestamp?: string | null;
}

export async function slashCompact(directive: string): Promise<SlashCompactResult> {
  return invoke<SlashCompactResult>(SLASH_COMMANDS.compact, { directive });
}

export async function recordSlashProbeSummary(summary: SlashProbeSummary): Promise<SlashProbeSummary> {
  return invoke<SlashProbeSummary>(SLASH_COMMANDS.recordProbe, { summary });
}
