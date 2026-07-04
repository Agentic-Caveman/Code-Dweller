import type { ConsoleShell } from "../ipc/console";

export function shellLabel(shell: ConsoleShell) {
  return shell === "wslBash" ? "WSL bash" : "PowerShell";
}

export function exitMarkerCommand(shell: ConsoleShell) {
  if (shell === "wslBash") {
    return "printf '__CODEDWELLER_EXIT:%s\\n' \"$?\"\n";
  }
  return [
    "$__codedweller_ok=$?;",
    "$__codedweller_code=if ($global:LASTEXITCODE -is [int]) { $global:LASTEXITCODE } elseif ($__codedweller_ok) { 0 } else { 1 };",
    "Write-Host \"__CODEDWELLER_EXIT:$__codedweller_code\"",
    "\r",
  ].join(" ");
}

function singleQuote(value: string) {
  return `'${value.replace(/'/g, "''")}'`;
}

export function consoleCdCommand(shell: ConsoleShell, cwd: string) {
  if (shell === "wslBash") {
    return `cd "$(wslpath ${singleQuote(cwd)})"`;
  }
  return `Set-Location -LiteralPath ${singleQuote(cwd)}`;
}
