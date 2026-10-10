import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

function source(path: string): string {
  return readFileSync(resolve(import.meta.dir, "..", path), "utf8");
}

describe("Request Capture settings", () => {
  const app = source("App.tsx");
  const ipc = source("ipc/requestCapture.ts");
  const backend = readFileSync(
    resolve(import.meta.dir, "..", "..", "src-tauri", "src", "request_capture.rs"),
    "utf8",
  );

  test("Settings exposes an explicit opt-in Request Capture section", () => {
    expect(app).toContain('  | "request-capture"');
    expect(app).toContain('{ id: "request-capture", label: "Request Capture", icon: FileText }');
    expect(app).toContain('{activeSection === "request-capture" && <RequestCaptureSettingsCard />}');
    expect(app).toContain('dataKey="request-capture-enabled"');
    expect(app).toContain("Complete serialized JSON bodies can consume significant disk space.");
    expect(app).toContain("data-request-capture-open-folder");
  });

  test("retention and session-deletion semantics are visible and wired", () => {
    for (const value of ["session", "7_days", "30_days", "90_days", "forever"]) {
      expect(app).toContain(`value: "${value}"`);
    }
    expect(app).toContain("Deleting a session always deletes that session's captures");
    expect(backend).toContain("pub fn remove_session_captures");
  });

  test("capture uses backend-owned commands and credential-safe status", () => {
    expect(ipc).toContain('getState: "request_capture_get_state"');
    expect(ipc).toContain('updateSettings: "request_capture_update_settings"');
    expect(ipc).toContain('clear: "request_capture_clear"');
    expect(backend).toContain("crate::secret_sanitizer::commit_json_value");
    expect(backend).toContain("CaptureStatus::Sanitized");
    expect(backend).toContain("raw_sha256");
    expect(backend).toContain("stored_sha256");
  });
});
