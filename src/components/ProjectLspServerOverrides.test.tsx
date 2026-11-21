import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act } from "react";
import { create, type ReactTestRenderer } from "react-test-renderer";

const { getLanguageSourceModes, pickExplicitLanguageSource, setLanguageSourceMode } = vi.hoisted(() => ({
  getLanguageSourceModes: vi.fn(),
  pickExplicitLanguageSource: vi.fn(),
  setLanguageSourceMode: vi.fn(),
}));
vi.mock("../lib/projectLsp", async () => ({
  ...(await vi.importActual<typeof import("../lib/projectLsp")>("../lib/projectLsp")),
  getLanguageSourceModes,
  pickExplicitLanguageSource,
  setLanguageSourceMode,
}));
import { ProjectLspServerOverrides } from "./ProjectLspServerOverrides";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
let view: ReactTestRenderer | undefined;
const choices = [
  {
    language: "rust" as const,
    mode: { mode: "auto" as const },
    legacyNativeOverride: "legacy source",
    customVersions: [],
    customUnavailableReason: "no trusted alternate catalog is published",
  },
  {
    language: "python" as const,
    mode: { mode: "auto" as const },
    customVersions: [],
    customUnavailableReason: "no trusted alternate catalog is published",
  },
  {
    language: "typescript" as const,
    mode: { mode: "managed" as const },
    customVersions: [],
    customUnavailableReason: "no trusted alternate catalog is published",
  },
  {
    language: "go" as const,
    mode: { mode: "auto" as const },
    customVersions: [],
    customUnavailableReason: "no trusted alternate catalog is published",
  },
];

beforeEach(() => {
  getLanguageSourceModes.mockReset().mockResolvedValue(choices);
  pickExplicitLanguageSource.mockReset();
  setLanguageSourceMode.mockReset();
});
afterEach(async () => {
  if (view) await act(async () => view!.unmount());
  view = undefined;
});

describe("language source modes", () => {
  it("hides Custom and its repeated status copy when no alternate catalog version exists", async () => {
    await act(async () => { view = create(<ProjectLspServerOverrides />); });
    expect(getLanguageSourceModes).toHaveBeenCalledTimes(1);
    for (const language of ["rust", "python", "typescript", "go"]) {
      const row = view!.root.findByProps({ "data-lsp-server-override": language });
      const select = row.findByType("select");
      expect(select.props.value).toBeDefined();
      expect(select.findAllByType("option").map((option) => option.props.value)).toEqual(
        language === "rust" || language === "go"
          ? ["auto", "managed", "explicit"]
          : ["auto", "managed"],
      );
      expect(select.props.className).toContain("w-72");
      expect(select.props.className).toContain("max-w-full");
      expect(select.findAllByProps({ value: "custom" })).toHaveLength(0);
      expect(row.findAllByProps({ "data-lsp-custom-unavailable": language })).toHaveLength(0);
    }
    expect(view!.root.findByProps({ "aria-label": "Python source" }).props.value).toBe("auto");
    expect(view!.root.findAllByProps({ "data-lsp-legacy-native-override": "rust" })).toHaveLength(0);
    expect(setLanguageSourceMode).not.toHaveBeenCalled();
  });

  it("renders a migrated native executable path and digest as its pinned source", async () => {
    const executable = "C:\\tools\\rust-analyzer.exe";
    const expectedSha256 = "b".repeat(64);
    getLanguageSourceModes.mockResolvedValue(choices.map((choice) => choice.language === "rust"
      ? { ...choice, mode: { mode: "explicit", executable, expectedSha256 }, legacyNativeOverride: "obsolete override" }
      : choice));
    await act(async () => { view = create(<ProjectLspServerOverrides />); });

    const row = view!.root.findByProps({ "data-lsp-server-override": "rust" });
    expect(row.findByType("select").props.value).toBe("explicit");
    expect(row.findAllByType("option").map((option) => option.props.value)).toEqual(["auto", "managed", "explicit"]);
    expect(row.findAllByType("option").find((option) => option.props.value === "explicit")?.props.disabled).toBeUndefined();
    const identity = row.findByProps({ "data-lsp-explicit-source": "rust" }).children.join(" ");
    expect(identity).toContain(executable);
    expect(identity).toContain(expectedSha256);
    expect(row.findAllByProps({ "data-lsp-legacy-native-override": "rust" })).toHaveLength(0);
    expect(setLanguageSourceMode).not.toHaveBeenCalled();
  });

  it("saves only the native executable and digest returned by the operator picker", async () => {
    const selected = {
      mode: "explicit" as const,
      executable: "C:\\tools\\rust-analyzer.exe",
      expectedSha256: "c".repeat(64),
    };
    pickExplicitLanguageSource.mockResolvedValue(selected);
    setLanguageSourceMode.mockResolvedValue({
      language: "rust",
      mode: selected,
      customVersions: [],
      customUnavailableReason: null,
    });
    await act(async () => { view = create(<ProjectLspServerOverrides />); });

    const row = view!.root.findByProps({ "data-lsp-server-override": "rust" });
    await act(async () => row.findByType("select").props.onChange({ target: { value: "explicit" } }));

    expect(pickExplicitLanguageSource).toHaveBeenCalledWith("rust");
    expect(setLanguageSourceMode).toHaveBeenCalledWith("rust", selected);
    expect(row.findByType("select").props.value).toBe("explicit");
    expect(view!.root.findByProps({ "data-lsp-server-override": "python" }).findAllByProps({ value: "explicit" })).toHaveLength(0);
  });

  it("leaves the prior source selected when the operator cancels the native executable picker", async () => {
    pickExplicitLanguageSource.mockResolvedValue(null);
    await act(async () => { view = create(<ProjectLspServerOverrides />); });

    const row = view!.root.findByProps({ "data-lsp-server-override": "go" });
    await act(async () => row.findByType("select").props.onChange({ target: { value: "explicit" } }));

    expect(row.findByType("select").props.value).toBe("auto");
    expect(setLanguageSourceMode).not.toHaveBeenCalled();
  });

  it("does not save Custom or silently select the pinned managed version when metadata is unavailable", async () => {
    await act(async () => { view = create(<ProjectLspServerOverrides />); });
    const root = view!.root.findByProps({ "data-lsp-server-override": "python" });
    await act(async () => root.findByProps({ "aria-label": "Python source" }).props.onChange({ target: { value: "custom" } }));
    expect(root.findByType("select").props.value).toBe("auto");
    expect(root.findByProps({ role: "alert" }).children.join(" ")).toContain("no trusted alternate catalog");
    expect(root.findAllByType("input")).toHaveLength(0);
    expect(setLanguageSourceMode).not.toHaveBeenCalled();
  });

  it("uses opaque broker-supplied catalog identity without rendering manual path or digest fields", async () => {
    const candidate = {
      version: "1.2.3",
      catalogPath: "C:\\broker\\catalogs\\python-1.2.3.json",
      catalogSha256: "a".repeat(64),
    };
    getLanguageSourceModes.mockResolvedValue(choices.map((choice) => choice.language === "python"
      ? { ...choice, customVersions: [candidate], customUnavailableReason: null }
      : choice));
    setLanguageSourceMode.mockResolvedValue({
      language: "python",
      mode: { mode: "custom", version: candidate.version, catalog_path: candidate.catalogPath, catalogSha256: candidate.catalogSha256 },
      customVersions: [candidate],
      customUnavailableReason: null,
    });
    await act(async () => { view = create(<ProjectLspServerOverrides />); });
    const root = view!.root.findByProps({ "data-lsp-server-override": "python" });
    await act(async () => root.findByProps({ "aria-label": "Python source" }).props.onChange({ target: { value: "custom" } }));
    expect(root.findByProps({ "aria-label": "Python custom version" }).props.value).toBe(candidate.version);
    expect(root.findAllByType("input")).toHaveLength(0);
    await act(async () => root.findByProps({ "aria-label": "Python install custom version" }).props.onClick());
    expect(setLanguageSourceMode).toHaveBeenCalledWith("python", {
      mode: "custom",
      version: candidate.version,
      catalog_path: candidate.catalogPath,
      catalogSha256: candidate.catalogSha256,
    });
  });

  it("keeps the saved mode and explains the backend error when IPC is unavailable", async () => {
    getLanguageSourceModes.mockReset().mockRejectedValue(new Error("unknown command"));
    await act(async () => {
      view = create(<ProjectLspServerOverrides />);
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    const root = view!.root.findByProps({ "data-lsp-server-override": "python" });
    expect(root.findByType("select").props.value).toBe("auto");
    expect(view!.root.findByProps({ "data-lsp-source-adapter-error": "true" })).toBeDefined();
    await act(async () => root.findByType("select").props.onChange({ target: { value: "managed" } }));
    expect(setLanguageSourceMode).not.toHaveBeenCalled();
    expect(root.findByType("select").props.value).toBe("auto");
  });
});
