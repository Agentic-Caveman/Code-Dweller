import { copyFileSync, existsSync, mkdirSync, rmSync, chmodSync } from "node:fs";
import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const release = process.argv.includes("--release");
const profile = release ? "release" : "debug";
const manifest = path.join(repoRoot, "src-tauri", "voice-runtime", "Cargo.toml");
const lockfile = path.join(repoRoot, "src-tauri", "voice-runtime", "Cargo.lock");
const targetDir = path.join(repoRoot, "src-tauri", "target", "voice-runtime-helper");
const vendorDir = path.join(repoRoot, "src-tauri", "vendor", "sherpa-onnx");
const resourceDir = path.join(repoRoot, "src-tauri", "resources", "voice-runtime");

const platformKey = `${process.platform}-${process.arch}`;
const archiveByPlatform = {
  "win32-x64": "sherpa-onnx-v1.13.6-win-x64-shared-MT-Release-lib.tar.bz2",
  "linux-x64": "sherpa-onnx-v1.13.6-linux-x64-shared-lib.tar.bz2",
  "linux-arm64": "sherpa-onnx-v1.13.6-linux-aarch64-shared-cpu-lib.tar.bz2",
  "darwin-x64": "sherpa-onnx-v1.13.6-osx-x64-shared-lib.tar.bz2",
  "darwin-arm64": "sherpa-onnx-v1.13.6-osx-arm64-shared-lib.tar.bz2",
};
const archiveName = archiveByPlatform[platformKey];
if (!archiveName) {
  throw new Error(`No sherpa build mapping for voice helper on ${platformKey}`);
}

const cargoArgs = ["build", "--manifest-path", manifest, "--target-dir", targetDir];
if (release) cargoArgs.push("--release");
if (existsSync(lockfile)) cargoArgs.push("--locked");

const env = { ...process.env };
const vendoredArchive = path.join(vendorDir, archiveName);
if (existsSync(vendoredArchive)) {
  // Internal builds can stay reproducible/offline. Public builds simply omit
  // this archive and sherpa-onnx-sys fetches the exact upstream release.
  env.SHERPA_ONNX_ARCHIVE_DIR = vendorDir;
} else {
  delete env.SHERPA_ONNX_ARCHIVE_DIR;
}

const build = spawnSync("cargo", cargoArgs, {
  cwd: repoRoot,
  env,
  stdio: "inherit",
  shell: false,
});
if (build.error) throw build.error;
if (build.status !== 0) process.exit(build.status ?? 1);

const executableName = process.platform === "win32"
  ? "codedweller-voice-runtime.exe"
  : "codedweller-voice-runtime";
const source = path.join(targetDir, profile, executableName);
if (!existsSync(source)) {
  throw new Error(`Voice helper build succeeded but ${source} does not exist`);
}

mkdirSync(resourceDir, { recursive: true });
for (const stale of ["codedweller-voice-runtime", "codedweller-voice-runtime.exe"]) {
  rmSync(path.join(resourceDir, stale), { force: true });
}
const destination = path.join(resourceDir, executableName);
copyFileSync(source, destination);
if (process.platform !== "win32") chmodSync(destination, 0o755);
console.log(`Voice helper ready: ${path.relative(repoRoot, destination)} (${profile})`);

