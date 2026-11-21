import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join, win32 } from "node:path";

export const SIGNING_KEY = join(homedir(), ".tauri", "code-dweller-updater.key");
export const SIGNING_PASSWORD = `${SIGNING_KEY}.password.dpapi`;

export function runSigningPowerShell(script, input = "", { spawn = spawnSync, env = process.env } = {}) {
  const args = ["-NoProfile", "-NonInteractive", "-Command", script];
  const run = (executable, environment) => spawn(executable, args, {
    env: { ...environment, CODE_DWELLER_DPAPI_FILE: SIGNING_PASSWORD },
    encoding: "utf8",
    input,
    windowsHide: true,
  });

  // Only fall back if PowerShell 7 is unavailable. A script failure (including
  // a bad vault password) must not be retried under a different interpreter.
  let result = run("pwsh.exe", env);
  if (result.error?.code === "ENOENT") {
    const windowsRoot = env.SystemRoot || env.WINDIR || env.windir;
    if (!windowsRoot) throw new Error("PowerShell 7 unavailable and Windows system root is unknown");
    const windowsModules = win32.join(windowsRoot, "System32", "WindowsPowerShell", "v1.0", "Modules");
    const programModules = env.ProgramFiles ? [win32.join(env.ProgramFiles, "WindowsPowerShell", "Modules")] : [];
    const fallbackEnv = { ...env, PSModulePath: [windowsModules, ...programModules].join(";") };
    result = run(win32.join(windowsRoot, "System32", "WindowsPowerShell", "v1.0", "powershell.exe"), fallbackEnv);
  }
  if (result.error || result.status !== 0) {
    throw new Error(`Windows signing password vault failed: ${result.error?.message ?? result.stderr?.trim() ?? result.status}`);
  }
  return result.stdout.trimEnd();
}

export function protectSigningPassword(password) {
  if (process.platform !== "win32") throw new Error("Local signing vault requires Windows DPAPI");
  runSigningPowerShell(`
    $ErrorActionPreference = 'Stop'
    $password = [Console]::In.ReadToEnd()
    $secret = ConvertTo-SecureString -String $password -AsPlainText -Force
    $encrypted = ConvertFrom-SecureString -SecureString $secret
    [IO.File]::WriteAllText($env:CODE_DWELLER_DPAPI_FILE, $encrypted)
  `, password);
}

export function updaterSigningEnvironment({ required = false } = {}) {
  if (process.env.TAURI_SIGNING_PRIVATE_KEY) {
    return { ...process.env };
  }
  const present = existsSync(SIGNING_KEY) && existsSync(SIGNING_PASSWORD);
  if (!present) {
    if (required) throw new Error("Release signing key unavailable. Run `bun scripts/setup-updater-signing.mjs` on your signing machine, or provide TAURI_SIGNING_PRIVATE_KEY and TAURI_SIGNING_PRIVATE_KEY_PASSWORD.");
    return null;
  }
  const password = runSigningPowerShell(`
    $ErrorActionPreference = 'Stop'
    $encrypted = [IO.File]::ReadAllText($env:CODE_DWELLER_DPAPI_FILE)
    $secret = ConvertTo-SecureString -String $encrypted
    $handle = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secret)
    try { [Console]::Out.Write([Runtime.InteropServices.Marshal]::PtrToStringBSTR($handle)) }
    finally { [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($handle) }
  `);
  if (!password) throw new Error("Signing password vault was empty");
  return {
    ...process.env,
    TAURI_SIGNING_PRIVATE_KEY: SIGNING_KEY,
    TAURI_SIGNING_PRIVATE_KEY_PASSWORD: password,
  };
}
