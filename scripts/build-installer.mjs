import { spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { fileURLToPath } from "node:url";
import { updaterSigningEnvironment } from "./lib/updater-signing.mjs";

if (process.env.RUSTFLAGS || process.env.CARGO_BUILD_RUSTFLAGS) {
  throw new Error("Unset RUSTFLAGS/CARGO_BUILD_RUSTFLAGS before building a public installer");
}
if (readFileSync(new URL("../src-tauri/src/paths.rs", import.meta.url), "utf8").includes("CONTROLLER_APP_DATA_ROOT")) {
  throw new Error("The controller checkout has hardcoded local data paths; build from the dev or public source checkout");
}

const windowsX64 = process.platform === "win32" && process.arch === "x64";
const shim = fileURLToPath(new URL("../src-tauri/resources/msys-shim/cdw-msys-shim.dll", import.meta.url));
if (windowsX64) {
  // The release executable pins these exact bytes at compile time. Build them
  // from the pinned source rather than accepting a stale or hand-copied DLL.
  const build = spawnSync(process.execPath, ["run", "build:msys-shim"], {
    stdio: "inherit",
    env: process.env,
  });
  if (build.error) throw build.error;
  if (build.status !== 0) throw new Error("MSYS shim build failed");
  if (!existsSync(shim)) throw new Error(`MSYS shim resource missing after build: ${shim}`);
}

const home = homedir();
const remaps = [...new Set([home, home.replaceAll("\\", "/")])]
  .map((prefix) => `--remap-path-prefix=${prefix}=/build-home`);
const flags = [process.env.CARGO_ENCODED_RUSTFLAGS, ...remaps].filter(Boolean).join("\x1f");
const args = ["run", "tauri", "build"];
if (windowsX64) args.push("--features", "msys-compat-shim");
const signingEnv = updaterSigningEnvironment({ required: Boolean(process.env.CODE_DWELLER_RELEASE_BUILD_ID) });
if (signingEnv) args.push("--config", "src-tauri/tauri.updater.conf.json");
console.log(signingEnv ? "Building signed updater artifacts" : "Building installer without updater artifacts (no signing key configured)");
const result = spawnSync(process.execPath, args, {
  stdio: "inherit",
  env: { ...(signingEnv ?? process.env), CARGO_ENCODED_RUSTFLAGS: flags },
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
