import { readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";
import {
  blankProgramChoices,
  buildProgramApprovals,
  choicesFromScan,
  INITIAL_PROGRAMS,
  withAutomaticProgramChoice,
  withManualProgramChoice,
} from "./firstRunProgramList";

describe("Approved Program List first run", () => {
  test("represents the eight initial programs with user-facing names", () => {
    expect(INITIAL_PROGRAMS).toEqual([
      { command: "git", label: "Git" },
      { command: "cargo", label: "Cargo" },
      { command: "rustc", label: "Rust" },
      { command: "bun", label: "Bun" },
      { command: "node", label: "Node" },
      { command: "python", label: "Python" },
      { command: "python3", label: "Python 3" },
      { command: "rg", label: "Ripgrep" },
    ]);
  });

  test("automatic discovery stages found paths without creating approvals by itself", () => {
    const choices = choicesFromScan([
      {
        command: "git",
        executable: "C:\\Program Files\\Git\\cmd\\git.exe",
      },
      { command: "python3", executable: null, candidates: [] },
    ]);

    expect(choices.git.executable).toBe("C:\\Program Files\\Git\\cmd\\git.exe");
    expect(choices.git.candidates).toEqual(["C:\\Program Files\\Git\\cmd\\git.exe"]);
    expect(choices.git.selected).toBe(true);
    expect(choices.python3.executable).toBeNull();
    expect(choices.python3.selected).toBe(false);
    expect(choices.bun.executable).toBeNull();
    // This helper only stages user-visible choices. Persistence is performed
    // later by FirstRunFlow after the explicit confirmation click.
    expect(buildProgramApprovals(choices)).toEqual([
      {
        command: "git",
        executable: "C:\\Program Files\\Git\\cmd\\git.exe",
        source: "automatic",
      },
    ]);
  });

  test("automatic discovery preserves every candidate and lets the user select a different installed version", () => {
    const python310 = "C:\\Python310\\python.exe";
    const python313 = "C:\\Users\\ghost\\AppData\\Local\\Programs\\Python\\Python313\\python.exe";
    const choices = choicesFromScan([
      { command: "python", executable: python310, candidates: [python310, python313] },
    ]);

    expect(choices.python.candidates).toEqual([python310, python313]);
    const changed = withAutomaticProgramChoice(choices, "python", python313);
    expect(changed.python.executable).toBe(python313);
    expect(changed.python.source).toBe("automatic");
    expect(changed.python.selected).toBe(true);
  });

  test("manual linking keeps the exact chosen executable and leaves missing programs optional", () => {
    const empty = blankProgramChoices("manual");
    const choices = withManualProgramChoice(
      empty,
      "bun",
      "C:\\Users\\ghost\\.bun\\bin\\bun.exe",
    );

    expect(buildProgramApprovals(choices)).toEqual([
      {
        command: "bun",
        executable: "C:\\Users\\ghost\\.bun\\bin\\bun.exe",
        source: "manual",
      },
    ]);
    expect(choices.python.executable).toBeNull();
  });

  test("the first-run component contains no Nomic setup and confirms programs before completing first run", () => {
    const source = readFileSync(new URL("./FirstRunFlow.tsx", import.meta.url), "utf8");

    expect(source).not.toMatch(/nomic/i);
    expect(source).not.toContain("searchExplorer");
    expect(source).not.toContain("Embedding Model");
    expect(source).toContain("Approved Program List");
    expect(source).toContain("Find programs automatically");
    expect(source).toContain("Choose programs manually");
    expect(source).toContain("Use these programs");
    expect(source).toContain("data-first-run-program-browse");
    expect(source).toContain("data-first-run-program-candidate");
    expect(source).toContain("data-first-run-program-scan-status");
    expect(source).toContain("data-first-run-agent-name-input");
    expect(source).toContain("data-first-run-user-name-input");
    expect(source).toContain("removed, moved, or changed");
    expect(source).toContain('invoke<string | string[] | null>("plugin:dialog|open"');

    const initializeAt = source.indexOf("await flintCapabilityInitialize(buildProgramApprovals(choices))");
    const completeAt = source.indexOf("await completeFirstRun()");
    expect(initializeAt).toBeGreaterThan(-1);
    expect(completeAt).toBeGreaterThan(initializeAt);
  });
});
