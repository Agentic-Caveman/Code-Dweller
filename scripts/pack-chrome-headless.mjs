#!/usr/bin/env node
// Package chrome-headless-shell as a SINGLE tar.bz2 for the opt-in install flow.
// The engine (deps_install.rs) downloads the one archive, verifies its sha256,
// and unpacks it — one upload, one download, no 290-file wall.
//
// The archive root is `binaries/chrome-headless-shell-win64/...` so it unpacks to
// exactly the layout browser_controller::bundled_browser_path expects inside the
// component dir. If the archive ever exceeds the R2 CLI's 300 MiB cap it is split
// into installer-reassembled parts (the engine supports parts + archive).
//
// Requires a bzip2-capable `tar` on PATH (GNU tar or bsdtar w/ bzip2). Usage:
//   node scripts/pack-chrome-headless.mjs [version]

import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { readFileSync, statSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO = join(HERE, "..");
const BINARIES = join(REPO, "src-tauri", "binaries");
const STAGE = join(REPO, "dist", "chrome-headless");
const BUCKET = "codedweller-downloads";
const BASE_URL = "https://dl.agenticcaveman.com";
const PART_SIZE = 280 * 1024 * 1024;

const version = process.argv[2] || "shell-v1";
const keyPrefix = `chrome/${version}`;
const ARCHIVE = "chrome-headless-shell-win64.tar.bz2";

mkdirSync(STAGE, { recursive: true });
const archivePath = join(STAGE, ARCHIVE);

// tar root = binaries/chrome-headless-shell-win64/... (unpacks into component dir)
console.log("Compressing chrome-headless-shell-win64 → tar.bz2 (this takes a moment)…");
try {
  execFileSync("tar", ["-cjf", archivePath, "-C", BINARIES, "binaries/chrome-headless-shell-win64"], {
    stdio: "inherit",
  });
} catch (err) {
  // -C BINARIES then a path starting with binaries/ would double up; tar from repo/src-tauri.
  execFileSync("tar", ["-cjf", archivePath, "-C", join(REPO, "src-tauri"), "binaries/chrome-headless-shell-win64"], {
    stdio: "inherit",
  });
}

const buf = readFileSync(archivePath);
const sha = (b) => createHash("sha256").update(b).digest("hex");
const sizeMb = (buf.length / 1048576).toFixed(0);

const uploads = [];
let fileEntry;
if (buf.length <= PART_SIZE) {
  uploads.push({ local: archivePath, key: `${keyPrefix}/${ARCHIVE}` });
  fileEntry = { url: `${BASE_URL}/${keyPrefix}/${ARCHIVE}`, sha256: sha(buf), archive: "tar.bz2" };
} else {
  const partsDir = join(STAGE, "parts");
  rmSync(partsDir, { recursive: true, force: true });
  mkdirSync(partsDir, { recursive: true });
  const partCount = Math.ceil(buf.length / PART_SIZE);
  const parts = [];
  for (let i = 0; i < partCount; i++) {
    const slice = buf.subarray(i * PART_SIZE, Math.min((i + 1) * PART_SIZE, buf.length));
    const partPath = join(partsDir, `${ARCHIVE}.part${i}`);
    writeFileSync(partPath, slice);
    uploads.push({ local: partPath, key: `${keyPrefix}/parts/${ARCHIVE}.part${i}` });
    parts.push({ url: `${BASE_URL}/${keyPrefix}/parts/${ARCHIVE}.part${i}`, sha256: sha(slice) });
  }
  fileEntry = { sha256: sha(buf), archive: "tar.bz2", parts };
}

const manifest = { component: "chrome-headless", version, files: [fileEntry] };
const manifestPath = join(STAGE, "manifest.json");
writeFileSync(manifestPath, JSON.stringify(manifest, null, 2));

console.log(`\nArchive: ${archivePath} (${sizeMb} MiB)`);
console.log(`Manifest: ${manifestPath}\n`);
console.log("Upload commands (--remote is REQUIRED — without it wrangler writes to a local emulator):\n");
for (const { local, key } of uploads) {
  console.log(`bunx wrangler r2 object put ${BUCKET}/${key} --file="${local}" --remote`);
}
console.log(`bunx wrangler r2 object put ${BUCKET}/chrome/manifest.json --file="${manifestPath}" --remote`);
console.log(`\nManifest will be live at: ${BASE_URL}/chrome/manifest.json\n`);
