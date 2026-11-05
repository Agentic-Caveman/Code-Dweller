$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $PSCommandPath
$repoRoot = (Resolve-Path (Join-Path $scriptDir "..")).Path

$env:CODE_DWELLER_SOURCE_ROOT = $repoRoot

Push-Location $repoRoot
try {
  bun run tauri dev
} finally {
  Pop-Location
}
