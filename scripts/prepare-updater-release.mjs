// Stage signed Windows update files for an operator-controlled R2 upload.
// Upload immutable installer and signature FIRST; publish latest.json LAST.
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { stageWindowsUpdate, releaseNotesForVersion, DEFAULT_UPDATE_BASE } from "./lib/updater-release.mjs";

const root = resolve(import.meta.dirname, "..");
const bundleDir = resolve(root, "src-tauri/target/release/bundle");
const version = JSON.parse(readFileSync(resolve(root, "package.json"), "utf8")).version;
const outputDir = resolve(bundleDir, "updater-staging");
const changelog = resolve(root, "CHANGELOG.md");
const notes = existsSync(changelog) ? releaseNotesForVersion(readFileSync(changelog, "utf8"), version) : undefined;
const result = stageWindowsUpdate({ bundleDir, outputDir, version, notes, baseUrl: DEFAULT_UPDATE_BASE });
console.log(`Signed update staged: ${result.file}`);
console.log(`Signature: ${result.signatureFile}`);
console.log(`SHA-256: ${result.digest}`);
console.log(`Latest manifest: ${resolve(outputDir, "latest.json")}`);
console.log(`Upload release files to ${DEFAULT_UPDATE_BASE}/releases/${version}/ before publishing ${DEFAULT_UPDATE_BASE}/latest.json`);
console.log("Nothing has been uploaded. The public update feed remains unchanged.");
