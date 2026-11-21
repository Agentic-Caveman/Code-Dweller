import { beforeEach, describe, expect, it, vi } from "vitest";
const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("../diagnostics/transitionInstrumentation", () => ({ invoke }));
import { getLanguageSourceModes, getProjectLsp, setLanguageSourceMode } from "./projectLsp";

beforeEach(() => { invoke.mockReset(); });
describe("project LSP operator preferences", () => {
  it("reads without starting servers or downloading components", async () => {
    const preference = { root: "e:\\project", enabled: false, idleMinutes: 10 };
    invoke.mockResolvedValue(preference);
    expect(await getProjectLsp("E:/project")).toEqual(preference);
    expect(invoke.mock.calls).toEqual([["project_lsp_get", { root: "E:/project" }]]);
  });
  it("uses the four-language source-mode IPC shape", async () => {
    const modes = [
      { language: "rust" as const, mode: { mode: "auto" as const } },
      { language: "python" as const, mode: { mode: "managed" as const } },
      { language: "typescript" as const, mode: { mode: "auto" as const } },
      { language: "go" as const, mode: { mode: "auto" as const } },
    ];
    invoke.mockResolvedValueOnce(modes).mockResolvedValueOnce(modes[1]);
    expect(await getLanguageSourceModes()).toEqual(modes);
    await setLanguageSourceMode("python", {
      mode: "custom",
      version: "1.2.3",
      catalog_path: "C:\\catalogs\\python.json",
      catalogSha256: "a".repeat(64),
    });
    expect(invoke.mock.calls).toEqual([
      ["project_lsp_source_modes", {}],
      ["project_lsp_source_mode_set", {
        language: "python",
        mode: {
          mode: "custom",
          version: "1.2.3",
          catalog_path: "C:\\catalogs\\python.json",
          catalogSha256: "a".repeat(64),
        },
      }],
    ]);
  });
});
