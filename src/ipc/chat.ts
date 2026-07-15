import { getBootContext, type BootContext } from "./boot";

export type CavemanPrompt = BootContext;









export function readCavemanPrompt(mode?: "agentic" | "caveman" | "code"): Promise<CavemanPrompt> {
  return getBootContext(mode);
}
