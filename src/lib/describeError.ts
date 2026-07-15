// Extract a human-readable message from an unknown thrown value.
//
// Tauri `invoke` rejects command errors as the serialized error value, not an
// `Error`. The backend `CommandError` serializes to `{ code, message }`, so the
// naive `String(error)` renders "[object Object]". This helper unwraps Errors,
// strings, and `{ message }` / `{ code, message }` objects to a readable string.
export function describeError(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  if (error && typeof error === "object") {
    const record = error as Record<string, unknown>;
    if (typeof record.message === "string" && record.message.trim()) {
      return record.message;
    }
    if (typeof record.error === "string" && record.error.trim()) {
      return record.error;
    }
    try {
      const json = JSON.stringify(error);
      if (json && json !== "{}") return json;
    } catch {
      // non-serializable object — fall through to the generic fallback below
    }
    // An object with no usable message never renders as "[object Object]".
    return "Unknown error";
  }
  return String(error);
}
