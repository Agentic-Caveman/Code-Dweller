import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";

export const DEFAULT_UPDATE_BASE = "https://dl.agenticcaveman.com/code-dweller/updates/stable";

// Validates the public minisign envelope and Tauri's trusted filename/version
// annotations. Cryptographic signature verification is performed by the app.
export function checkUpdaterSignatureEnvelope(signature, filename, version) {
  if (!signature.startsWith("dW50cnVzdGVk") || signature.length < 100) {
    throw new Error("Updater signature is not a base64-encoded minisign envelope");
  }
  const decoded = Buffer.from(signature, "base64").toString("utf8").trimEnd();
  const lines = decoded.split("\n");
  if (lines.length !== 4 || !lines[0].startsWith("untrusted comment: ")
      || !lines[2].startsWith("trusted comment: ")
      || !lines[2].includes(`\tfile:${filename}\tversion:${version}`)) {
    throw new Error(`Updater signature metadata does not match ${filename} version ${version}`);
  }
}

// Release-specific changelog text; do not carry an earlier release's advice forward.
export function releaseNotesForVersion(changelog, version) {
  const lines = changelog.split(/\r?\n/);
  const start = lines.findIndex((line) => line.trim() === `## ${version}`);
  if (start < 0) return undefined;
  const next = lines.findIndex((line, index) => index > start && /^##\s/.test(line));
  return lines.slice(start + 1, next < 0 ? undefined : next).join("\n").trim() || undefined;
}

export function stageWindowsUpdate({ bundleDir, outputDir, version, notes, baseUrl = DEFAULT_UPDATE_BASE, now = new Date() }) {
  if (!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(version)) throw new Error("Release version must be SemVer");
  const origin = new URL(baseUrl);
  if (origin.protocol !== "https:" || origin.search || origin.hash) throw new Error("Update base URL must be HTTPS without query or fragment");
  const nsis = join(bundleDir, "nsis");
  if (!existsSync(nsis)) throw new Error(`NSIS installer directory missing: ${nsis}`);
  const candidates = readdirSync(nsis).filter((name) => name.endsWith("-setup.exe"));
  if (candidates.length !== 1) throw new Error(`Expected exactly one NSIS setup EXE, found ${candidates.length}`);
  const filename = candidates[0];
  if (!filename.includes(`_${version}_`)) throw new Error(`NSIS installer version does not match release ${version}: ${filename}`);
  const installerPath = join(nsis, filename);
  const sigPath = `${installerPath}.sig`;
  if (!existsSync(sigPath)) throw new Error(`Signed updater artifact missing: ${sigPath}`);
  const signature = readFileSync(sigPath, "utf8").trim();
  checkUpdaterSignatureEnvelope(signature, filename, version);
  const fileBytes = readFileSync(installerPath);
  if (fileBytes.length < 100_000 || fileBytes.subarray(0, 2).toString() !== "MZ") {
    throw new Error(`NSIS setup EXE does not resemble a Windows PE installer: ${installerPath}`);
  }
  const target = join(outputDir, "releases", version);
  mkdirSync(target, { recursive: true });
  for (const source of [installerPath, sigPath]) {
    const destination = join(target, basename(source));
    if (existsSync(destination) && !readFileSync(destination).equals(readFileSync(source))) {
      throw new Error(`Refusing to overwrite different bytes in immutable release: ${destination}`);
    }
    if (!existsSync(destination)) copyFileSync(source, destination);
  }
  const base = baseUrl.replace(/\/+$/, "");
  const manifest = {
    version,
    pub_date: now.toISOString(),
    ...(notes ? { notes } : {}),
    platforms: {
      "windows-x86_64": {
        url: `${base}/releases/${encodeURIComponent(version)}/${encodeURIComponent(filename)}`,
        signature,
      },
    },
  };
  const digest = createHash("sha256").update(fileBytes).digest("hex");
  writeFileSync(join(outputDir, "latest.json"), JSON.stringify(manifest, null, 2) + "\n");
  return { manifest, file: join(target, filename), signatureFile: join(target, `${filename}.sig`), digest };
}
