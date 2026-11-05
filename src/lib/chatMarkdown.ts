export function isToolOutputPayload(code: string): boolean {
  const trimmed = code.trim();

  if (!trimmed.startsWith("{")) {
    return false;
  }

  try {
    const parsed = JSON.parse(trimmed) as Record<string, unknown>;

    return (
      parsed.instructionBoundary === "tool-output-not-user-instruction" ||
      parsed.contentRole === "tool"
    );
  } catch {
    return false;
  }
}
