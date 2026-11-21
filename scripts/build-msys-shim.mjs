// Build the production x64 MSYS compatibility shim and stage the exact bytes
// the release build pins into src-tauri/resources/msys-shim.
//
// The shim source and its Detours dependency are pinned by
// docs/diagnostics/pipe-compatibility-poc/build.ts. This script only adds the
// release-resource step so `tauri build` can bundle the same artifact.
import { createHash } from "node:crypto";
import { copyFileSync, mkdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

if (process.platform !== "win32" || process.arch !== "x64") {
  throw new Error("the production MSYS shim is an x64 Windows artifact");
}

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const built = join(root, "src-tauri/target/pipe-compatibility-poc/cdw-msys-shim.dll");
const resourceDir = join(root, "src-tauri/resources/msys-shim");
const resource = join(resourceDir, "cdw-msys-shim.dll");

const build = Bun.spawnSync(["bun", "run", join(root, "docs/diagnostics/pipe-compatibility-poc/build.ts")], {
  cwd: root,
  stdout: "pipe",
  stderr: "pipe",
});
if (build.exitCode !== 0) {
  throw new Error(`shim build failed\n${build.stdout}\n${build.stderr}`);
}

const bytes = readFileSync(built);
if (bytes.subarray(0, 2).toString("ascii") !== "MZ") {
  throw new Error("built shim is not a Windows PE image");
}
const peOffset = bytes.readUInt32LE(0x3c);
const machine = bytes.readUInt16LE(peOffset + 4);
if (machine !== 0x8664) {
  throw new Error(`built shim has unexpected PE machine 0x${machine.toString(16)}; expected x64`);
}

mkdirSync(resourceDir, { recursive: true });
copyFileSync(built, resource);
const sha256 = createHash("sha256").update(readFileSync(resource)).digest("hex");
console.log(`MSYS shim ${statSync(resource).size} bytes sha256=${sha256} -> ${resource}`);
