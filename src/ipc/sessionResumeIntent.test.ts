import { afterEach, expect, test } from "bun:test";
import { sessionExecutionResume, sessionExecutionResumeForUserSend } from "./sessions";

const runtime = globalThis as typeof globalThis & { window?: unknown; __TAURI_INTERNALS__?: unknown };
const hadWindow = Object.prototype.hasOwnProperty.call(runtime, "window");
const oldWindow = runtime.window;
const hadInternals = Object.prototype.hasOwnProperty.call(runtime, "__TAURI_INTERNALS__");
const oldInternals = runtime.__TAURI_INTERNALS__;

afterEach(() => {
  if (hadWindow) runtime.window = oldWindow;
  else delete runtime.window;
  if (hadInternals) runtime.__TAURI_INTERNALS__ = oldInternals;
  else delete runtime.__TAURI_INTERNALS__;
});

test("only an explicit new Human send uses the provider-hold-preserving preflight", async () => {
  const calls: Array<{ command: string; args: Record<string, unknown> }> = [];
  runtime.window = runtime;
  runtime.__TAURI_INTERNALS__ = {
    invoke: async (command: string, args: Record<string, unknown>) => {
      calls.push({ command, args });
      return { sessionId: args.sessionId, resumed: false };
    },
  };

  await sessionExecutionResume("lisa-110");
  await sessionExecutionResumeForUserSend("lisa-110");

  expect(calls.map(({ command }) => command)).toEqual(["session_execution_resume", "session_execution_resume"]);
  expect(calls[0].args.forUserSend).toBeUndefined();
  expect(calls[1].args).toMatchObject({ sessionId: "lisa-110", forUserSend: true });
  expect(calls[1].args.target).toBeUndefined();
});
