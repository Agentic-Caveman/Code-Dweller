import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { homedir } from "node:os";

if (process.env.RUSTFLAGS || process.env.CARGO_BUILD_RUSTFLAGS) {
  throw new Error("Unset RUSTFLAGS/CARGO_BUILD_RUSTFLAGS before building a public installer");
}
if (readFileSync(new URL("../src-tauri/src/paths.rs", import.meta.url), "utf8").includes("CONTROLLER_APP_DATA_ROOT")) {
  throw new Error("The controller checkout has hardcoded local data paths; build from the dev or public source checkout");
}

const home = homedir();
const remaps = [...new Set([home, home.replaceAll("\\", "/")])]
  .map((prefix) => `--remap-path-prefix=${prefix}=/build-home`);
const flags = [process.env.CARGO_ENCODED_RUSTFLAGS, ...remaps].filter(Boolean).join("\x1f");
const result = spawnSync(process.execPath, ["run", "tauri", "build"], {
  stdio: "inherit",
  env: { ...process.env, CARGO_ENCODED_RUSTFLAGS: flags },
});
if (result.error) throw result.error;
if (result.status === 0 && process.platform === "win32") {
  const user = home.split(/[\\/]/).at(-1);
  const binary = readFileSync(new URL("../src-tauri/target/release/code-dweller.exe", import.meta.url));
  if ([`\\${user}\\`, `/${user}/`, `/build-home\\${user}\\`].some((part) => binary.includes(Buffer.from(part)))) {
    throw new Error("Release executable contains a local account path");
  }
}
process.exit(result.status ?? 1);
