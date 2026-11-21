import { describe, expect, test } from "bun:test";
import { runSigningPowerShell } from "./updater-signing.mjs";

const env = {
  SystemRoot: "C:\\Windows",
  ProgramFiles: "C:\\Program Files",
  PSModulePath: "C:\\Program Files\\PowerShell\\7\\Modules;C:\\custom\\modules",
};

describe("signing PowerShell selection", () => {
  test("prefers PowerShell 7, retaining input and vault path", () => {
    const calls = [];
    const output = runSigningPowerShell("Write-Output ok", "secret-input", {
      env,
      spawn: (...args) => {
        calls.push(args);
        return { status: 0, stdout: "ok\r\n" };
      },
    });
    expect(output).toBe("ok");
    expect(calls).toHaveLength(1);
    expect(calls[0][0]).toBe("pwsh.exe");
    expect(calls[0][1]).toEqual(["-NoProfile", "-NonInteractive", "-Command", "Write-Output ok"]);
    expect(calls[0][2].input).toBe("secret-input");
    expect(calls[0][2].windowsHide).toBe(true);
    expect(calls[0][2].env.CODE_DWELLER_DPAPI_FILE).toEndWith(".password.dpapi");
  });

  test("falls back only when pwsh is missing, isolating 5.1 modules", () => {
    const calls = [];
    const output = runSigningPowerShell("Write-Output ok", "secret-input", {
      env,
      spawn: (...args) => {
        calls.push(args);
        if (calls.length === 1) return { error: Object.assign(new Error("missing"), { code: "ENOENT" }) };
        return { status: 0, stdout: "ok\n" };
      },
    });
    expect(output).toBe("ok");
    expect(calls).toHaveLength(2);
    expect(calls[0][0]).toBe("pwsh.exe");
    expect(calls[1][0]).toBe("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    expect(calls[1][2].env.PSModulePath).toBe("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\Modules;C:\\Program Files\\WindowsPowerShell\\Modules");
    expect(calls[1][2].input).toBe("secret-input");
  });

  test("does not fall back when PowerShell 7 executes and fails", () => {
    const calls = [];
    expect(() => runSigningPowerShell("throw 'failed'", "secret-input", {
      env,
      spawn: (...args) => {
        calls.push(args);
        return { status: 1, stderr: "failed", stdout: "" };
      },
    })).toThrow("Windows signing password vault failed: failed");
    expect(calls).toHaveLength(1);
  });

  test("does not fall back on a PowerShell 7 launch error other than ENOENT", () => {
    const calls = [];
    expect(() => runSigningPowerShell("Write-Output ok", "", {
      env,
      spawn: (...args) => {
        calls.push(args);
        return { error: Object.assign(new Error("access denied"), { code: "EACCES" }) };
      },
    })).toThrow("access denied");
    expect(calls).toHaveLength(1);
  });

  test("fails closed if pwsh is missing and the Windows system root is unknown", () => {
    const calls = [];
    expect(() => runSigningPowerShell("Write-Output ok", "", {
      env: {},
      spawn: (...args) => {
        calls.push(args);
        return { error: Object.assign(new Error("missing"), { code: "ENOENT" }) };
      },
    })).toThrow("Windows system root is unknown");
    expect(calls).toHaveLength(1);
  });
});
