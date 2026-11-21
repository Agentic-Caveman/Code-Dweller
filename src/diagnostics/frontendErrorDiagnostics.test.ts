import { expect, mock, test } from "bun:test";

const writes: Array<{ command: string; args: Record<string, unknown> }> = [];
let failWrite = false;
mock.module("@tauri-apps/api/core", () => ({
  invoke: async (command: string, args: Record<string, unknown>) => {
    writes.push({ command, args });
    if (failWrite) throw new Error("write unavailable");
  },
}));
mock.module("../stores/sessionUiStore", () => ({
  useSessionUiStore: { getState: () => ({ activeSessionId: "sess-diagnostic-test" }) },
}));

const { recordFrontendError, flushFrontendErrorLogs } = await import("./frontendErrorDiagnostics");

test("persists React crash details, current session, source and timestamp before reload", async () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "__TAURI_INTERNALS__");
  Object.defineProperty(globalThis, "__TAURI_INTERNALS__", { configurable: true, value: {} });
  try {
    writes.length = 0;
    const error = new Error("render broke");
    recordFrontendError("react-caught", error, { componentStack: "\n  at BrokenMap" });
    recordFrontendError("window-error", "script failure", { source: "app.js:12:7" });
    await flushFrontendErrorLogs();
    expect(writes).toHaveLength(2);
    expect(writes[0].command).toBe("frontend_error_diagnostics_record");
    const first = writes[0].args.record as Record<string, unknown>;
    expect(first.kind).toBe("react-caught");
    expect(first.sessionId).toBe("sess-diagnostic-test");
    expect(first.message).toBe("Error: render broke");
    expect(first.stack).toContain("render broke");
    expect(first.componentStack).toContain("BrokenMap");
    expect(new Date(first.occurredAt as string).getTime()).toBeGreaterThan(0);
    expect((writes[1].args.record as { source: string }).source).toBe("app.js:12:7");
  } finally {
    if (previous) Object.defineProperty(globalThis, "__TAURI_INTERNALS__", previous);
    else Reflect.deleteProperty(globalThis, "__TAURI_INTERNALS__");
  }
});

test("does not serialize arbitrary rejection objects and tolerates write failure", async () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "__TAURI_INTERNALS__");
  Object.defineProperty(globalThis, "__TAURI_INTERNALS__", { configurable: true, value: {} });
  const originalWarn = console.warn;
  console.warn = () => undefined;
  try {
    failWrite = true;
    writes.length = 0;
    recordFrontendError("unhandled-rejection", { secret: "do-not-log" });
    await flushFrontendErrorLogs();
    expect(JSON.stringify(writes[0])).not.toContain("do-not-log");
    expect((writes[0].args.record as { message: string }).message).toBe("Non-Error thrown (object)");
  } finally {
    failWrite = false;
    console.warn = originalWarn;
    if (previous) Object.defineProperty(globalThis, "__TAURI_INTERNALS__", previous);
    else Reflect.deleteProperty(globalThis, "__TAURI_INTERNALS__");
  }
});
