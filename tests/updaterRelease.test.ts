import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { stageWindowsUpdate, releaseNotesForVersion } from "../scripts/lib/updater-release.mjs";

const roots: string[] = [];
afterEach(() => { for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true }); });

function fixture() {
  const root = mkdtempSync(join(tmpdir(), "code-dweller-updater-"));
  roots.push(root);
  const bundleDir = join(root, "bundle");
  const outputDir = join(root, "out");
  const nsis = join(bundleDir, "nsis");
  mkdirSync(nsis, { recursive: true });
  const installer = join(nsis, "code-dweller_0.2.0_x64-setup.exe");
  const bytes = Buffer.alloc(100_000);
  bytes.write("MZ");
  writeFileSync(installer, bytes);
  const sig = Buffer.from([
    "untrusted comment: signature from tauri secret key",
    "A".repeat(100),
    "trusted comment: timestamp:1793387152\tfile:code-dweller_0.2.0_x64-setup.exe\tversion:0.2.0",
    "B".repeat(100),
  ].join("\n")).toString("base64");
  writeFileSync(`${installer}.sig`, sig);
  return { bundleDir, outputDir, installer };
}

describe("Windows updater release staging", () => {
  test("stages immutable installer and signature with a platform-specific HTTPS update manifest", () => {
    const { bundleDir, outputDir } = fixture();
    const notes = releaseNotesForVersion("# Changelog\n## 0.2.0\nUpdate llama.cpp separately if available.\n## 0.1.0\nPrevious release.", "0.2.0");
    expect(releaseNotesForVersion("## 0.2.0\nRuntime update", "0.3.0")).toBeUndefined();
    const result = stageWindowsUpdate({ bundleDir, outputDir, version: "0.2.0", notes, now: new Date("2026-10-30T18:00:00Z") });
    const manifest = JSON.parse(readFileSync(join(outputDir, "latest.json"), "utf8"));
    expect(manifest.version).toBe("0.2.0");
    expect(manifest.notes).toBe("Update llama.cpp separately if available.");
    expect(manifest.platforms["windows-x86_64"].url).toContain("/releases/0.2.0/code-dweller_0.2.0_x64-setup.exe");
    expect(manifest.platforms["windows-x86_64"].signature).toBeTruthy();
    expect(result.digest).toHaveLength(64);
  });

  test("refuses missing signatures, invalid versions, and non-HTTPS update endpoints", () => {
    const { bundleDir, outputDir, installer } = fixture();
    rmSync(`${installer}.sig`);
    expect(() => stageWindowsUpdate({ bundleDir, outputDir, version: "0.2.0" })).toThrow("Signed updater artifact missing");
    expect(() => stageWindowsUpdate({ bundleDir, outputDir, version: "bad" })).toThrow("SemVer");
    expect(() => stageWindowsUpdate({ bundleDir, outputDir, version: "0.2.0", baseUrl: "http://example.com" })).toThrow("HTTPS");
  });

  test("refuses publishing another app version under a newer manifest", () => {
    const { bundleDir, outputDir } = fixture();
    expect(() => stageWindowsUpdate({ bundleDir, outputDir, version: "0.3.0" })).toThrow("does not match release");
  });

  test("refuses a signed artifact belonging to a different file or version", () => {
    const { bundleDir, outputDir, installer } = fixture();
    const mismatched = Buffer.from([
      "untrusted comment: signature from tauri secret key", "A".repeat(100),
      "trusted comment: timestamp:1793387152\tfile:other.exe\tversion:0.2.0", "B".repeat(100),
    ].join("\n")).toString("base64");
    writeFileSync(`${installer}.sig`, mismatched);
    expect(() => stageWindowsUpdate({ bundleDir, outputDir, version: "0.2.0" })).toThrow("does not match");
  });

  test("will not replace bytes already staged as an immutable version", () => {
    const { bundleDir, outputDir, installer } = fixture();
    stageWindowsUpdate({ bundleDir, outputDir, version: "0.2.0" });
    writeFileSync(installer, Buffer.concat([Buffer.from("MZ"), Buffer.alloc(100_001, 1)]));
    expect(() => stageWindowsUpdate({ bundleDir, outputDir, version: "0.2.0" })).toThrow("Refusing to overwrite");
  });
});
