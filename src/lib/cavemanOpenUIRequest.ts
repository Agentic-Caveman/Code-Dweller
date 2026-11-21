/** UI is an available response format in these modes, regardless of wording.
 * The model makes the presentation choice; this function is never a question
 * classifier or a hardcoded trigger list. Code Dweller mode is unchanged. */
export function offersCavemanGeneratedUI(mode: "caveman" | "agentic" | "code"): boolean {
  return mode === "caveman" || mode === "agentic";
}

/** Accept both fenced OpenUI and the native, unfenced OpenUI Lang that the
 * framework's generation prompt asks models to emit. This is only a rendering
 * signal, never permission to execute an action. */
export function hasCavemanOpenUI(content: string): boolean {
  return /^\s*```openui\s*$/im.test(content) ||
    /^\s*root\s*=\s*(?:Board|Stack|Card)\s*\(/m.test(content);
}
