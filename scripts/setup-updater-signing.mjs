// Local one-time signing key setup. The private key and DPAPI-wrapped password
// stay OUTSIDE the repository. Back them up securely; do not rotate casually.
import { spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { SIGNING_KEY, SIGNING_PASSWORD, protectSigningPassword } from "./lib/updater-signing.mjs";

if (process.platform !== "win32") throw new Error("This local key setup uses Windows DPAPI");
if ([SIGNING_KEY, `${SIGNING_KEY}.pub`, SIGNING_PASSWORD].some(existsSync)) {
  throw new Error(`Signing material already exists at ${SIGNING_KEY}; refusing to overwrite or rotate the updater identity`);
}
mkdirSync(dirname(SIGNING_KEY), { recursive: true });
const password = randomBytes(48).toString("base64url");
const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const generated = spawnSync(process.execPath, ["tauri", "signer", "generate", "--ci", "-w", SIGNING_KEY, "-p", password], {
  cwd: root, encoding: "utf8", windowsHide: true,
});
if (generated.error || generated.status !== 0) {
  throw new Error(`Updater key generation failed: ${generated.error?.message ?? generated.stderr?.trim() ?? generated.status}`);
}
protectSigningPassword(password);
const pubkey = readFileSync(`${SIGNING_KEY}.pub`, "utf8").trim();
console.log(`Updater signing key created at ${SIGNING_KEY}`);
console.log(`Password protected for this Windows user using DPAPI at ${SIGNING_PASSWORD}`);
console.log("BACK UP the private key and its password separately before publishing the first release.");
console.log(`Public key (safe to put in tauri.conf.json):\n${pubkey}`);
