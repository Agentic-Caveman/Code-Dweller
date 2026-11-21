import { beforeEach, expect, test, vi } from "vitest";
import { authorizedSourcePath } from "./sourceFileActions";

const api = vi.hoisted(() => ({
  read: vi.fn(), extra: vi.fn(), search: vi.fn(), absolute: vi.fn(),
}));
vi.mock("../ipc/codeMode", () => ({
  codeModeReadWorkspaceFile: api.read,
  codeModeReadUserCitationFile: api.extra,
  codeModeWorkspaceFileSearch: api.search,
  codeModeWorkspaceAbsolutePath: api.absolute,
}));
beforeEach(() => {
  vi.clearAllMocks();
  api.read.mockResolvedValue({ path: "src/boot.rs", content: "" });
  api.absolute.mockResolvedValue("E:\\project\\src\\boot.rs");
  api.extra.mockResolvedValue({ path: "E:/approved/src/App.css", content: "body {}" });
});

test("exact project path uses only owning session's authorized backend readers", async () => {
  await expect(authorizedSourcePath("src/boot.rs:42", "worker")).resolves.toEqual({
    relative: "src/boot.rs", absolute: "E:\\project\\src\\boot.rs",
  });
  expect(api.read).toHaveBeenCalledExactlyOnceWith("src/boot.rs", "worker");
  expect(api.absolute).toHaveBeenCalledExactlyOnceWith("src/boot.rs", "worker");
  expect(api.search).not.toHaveBeenCalled();
});

test("missing basename is searched by exact filename within the same session", async () => {
  api.read.mockRejectedValueOnce(new Error("read workspace file metadata: os error 2"));
  api.search.mockResolvedValue({ files: [{ path: "src/boot.rs" }, { path: "notes/boot.rs.txt" }] });
  await authorizedSourcePath("boot.rs", "worker");
  expect(api.search).toHaveBeenCalledExactlyOnceWith("boot.rs", "worker");
  expect(api.read).toHaveBeenLastCalledWith("src/boot.rs", "worker");
});

test("ambiguous filenames and access denials never authorize OS actions", async () => {
  api.read.mockRejectedValueOnce(new Error("read workspace file metadata: os error 2"));
  api.search.mockResolvedValue({ files: [{ path: "src/boot.rs" }, { path: "other/boot.rs" }] });
  await expect(authorizedSourcePath("boot.rs", "worker")).rejects.toThrow("More than one");
  expect(api.absolute).not.toHaveBeenCalled();
  vi.clearAllMocks();
  api.read.mockRejectedValueOnce(new Error("Access denied (os error 5)"));
  await expect(authorizedSourcePath("boot.rs", "worker")).rejects.toThrow("Access denied");
  expect(api.search).not.toHaveBeenCalled();
});

test("explicit cited files use user-facing viewer authorization, not agent workspace access", async () => {
  await expect(authorizedSourcePath("E:/approved/src/App.css:467-518", "worker"))
    .resolves.toEqual({ relative: "E:/approved/src/App.css", absolute: "E:/approved/src/App.css", additional: true });
  expect(api.extra).toHaveBeenCalledWith("E:/approved/src/App.css", "worker");
  expect(api.read).not.toHaveBeenCalled();
  api.extra.mockRejectedValueOnce({ code: "tool_failed", message: "Cited file is outside the user's authorized viewing folders" });
  await expect(authorizedSourcePath("E:/foreign/secrets.txt", "worker"))
    .rejects.toMatchObject({ code: "tool_failed" });
  expect(api.read).not.toHaveBeenCalled();
});
