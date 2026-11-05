import { beforeEach, describe, expect, test, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("../diagnostics/transitionInstrumentation", () => ({ invoke }));

import { dependencyState } from "./deps";

describe("dependencyState IPC dedupe", () => {
  beforeEach(() => {
    invoke.mockReset();
    Object.defineProperty(globalThis, "__TAURI_INTERNALS__", {
      configurable: true,
      value: {},
    });
  });

  test("shares one in-flight state request for the same component", async () => {
    let resolveRequest!: (value: { id: string; installed: boolean; version: string; path: string }) => void;
    invoke.mockReturnValue(
      new Promise((resolve) => {
        resolveRequest = resolve;
      }),
    );

    const first = dependencyState("llama-runtime");
    const second = dependencyState("llama-runtime");

    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("dependency_state", { id: "llama-runtime" });

    resolveRequest({ id: "llama-runtime", installed: true, version: "1.0", path: "x" });
    await expect(first).resolves.toMatchObject({ installed: true });
    await expect(second).resolves.toMatchObject({ installed: true });
  });

  test("allows a new refresh after the shared request settles", async () => {
    invoke.mockResolvedValue({ id: "messaging-bridge", installed: true, version: "1.0", path: "x" });

    await dependencyState("messaging-bridge");
    await dependencyState("messaging-bridge");

    expect(invoke).toHaveBeenCalledTimes(2);
  });

  test("does not merge different component ids", async () => {
    invoke.mockResolvedValue({ id: "component", installed: true, version: "1.0", path: "x" });

    await Promise.all([dependencyState("llama-runtime"), dependencyState("messaging-bridge")]);

    expect(invoke).toHaveBeenCalledTimes(2);
  });
});
