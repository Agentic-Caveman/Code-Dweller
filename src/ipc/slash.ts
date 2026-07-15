import { invoke } from "../diagnostics/transitionInstrumentation";
import type { SlashRuntimeEvent } from "../lib/slashCommands";

export const SLASH_COMMANDS = {
  compact: "slash_compact",
  recordRuntimeEvent: "slash_record_runtime_event",
} as const;

export interface SlashCompactResult {
  compactFired: boolean;
  directive: string;
  timestamp: string;
}



export async function slashCompact(directive: string): Promise<SlashCompactResult> {
  return invoke<SlashCompactResult>(SLASH_COMMANDS.compact, { directive });
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

export async function slashRecordRuntimeEvent(event: SlashRuntimeEvent): Promise<void> {
  try {
    await invoke<void>(SLASH_COMMANDS.recordRuntimeEvent, { event });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
  }
}
