import { getBootContext, type BootContext } from "./boot";

export const CHAT_COMMANDS = {
  readCaveman: "chat_read_caveman",
} as const;

export type CavemanPrompt = BootContext;









export function readCavemanPrompt(mode?: "agentic" | "caveman" | "code"): Promise<CavemanPrompt> {
  return getBootContext(mode);
}
