import { invoke } from "@tauri-apps/api/core";
import { useSessionUiStore } from "../stores/sessionUiStore";

export type FrontendErrorKind =
  | "react-caught"
  | "react-uncaught"
  | "react-recoverable"
  | "window-error"
  | "unhandled-rejection";

const pending = new Set<Promise<void>>();

function bounded(value: string, limit: number): string {
  return value.slice(0, limit);
}

function errorDetails(thrown: unknown): { message: string; stack: string | null } {
  if (thrown instanceof Error) {
    return { message: bounded(`${thrown.name}: ${thrown.message}`, 4096), stack: thrown.stack ? bounded(thrown.stack, 16000) : null };
  }
  if (typeof thrown === "string") return { message: bounded(thrown, 4096), stack: null };
  // Avoid JSON-stringifying arbitrary thrown objects: they can contain user data.
  return { message: `Non-Error thrown (${typeof thrown})`, stack: null };
}

/** Save the exception on the backend before a renderer reload discards DevTools. */
export function recordFrontendError(
  kind: FrontendErrorKind,
  thrown: unknown,
  options: { componentStack?: string | null; source?: string | null } = {},
): void {
  if (!("__TAURI_INTERNALS__" in globalThis)) return;
  const details = errorDetails(thrown);
  let sessionId: string | null = null;
  try {
    sessionId = useSessionUiStore.getState().activeSessionId;
  } catch {
    // Early startup failures can precede session store initialization.
  }
  const record = {
    kind,
    occurredAt: new Date().toISOString(),
    sessionId,
    ...details,
    componentStack: options.componentStack ? bounded(options.componentStack, 16000) : null,
    source: options.source ? bounded(options.source, 1024) : null,
  };
  try {
    const write = invoke<void>("frontend_error_diagnostics_record", { record })
      .catch((error) => { console.warn("[frontend-error-diag] persistence failed:", error); });
    pending.add(write);
    void write.finally(() => { pending.delete(write); });
  } catch (error) {
    console.warn("[frontend-error-diag] persistence unavailable:", error);
  }
}

/** Keep the crash-screen Reload action from racing outstanding diagnostic writes. */
export async function flushFrontendErrorLogs(timeoutMs = 1500): Promise<void> {
  if (pending.size === 0) return;
  let timeout: ReturnType<typeof setTimeout> | undefined;
  try {
    await Promise.race([
      Promise.allSettled([...pending]),
      new Promise<void>((resolve) => { timeout = setTimeout(resolve, timeoutMs); }),
    ]);
  } finally {
    if (timeout !== undefined) clearTimeout(timeout);
  }
}
