import { beforeEach, expect, test, vi } from "vitest";
import { authorizedSourcePath } from "./sourceFileActions";

const api = vi.hoisted(() => ({
  resolve: vi.fn(), search: vi.fn(),
}));
vi.mock("../ipc/codeMode", () => ({
  codeModeResolveUserCitationPath: api.resolve,
  codeModeWorkspaceFileSearch: api.search,
}));
beforeEach(() => {
  vi.clearAllMocks();
  api.resolve.mockResolvedValue("E:\\project\\src\\boot.rs");
});

test("exact project path uses the user-only metadata resolver", async () => {
  await expect(authorizedSourcePath("src/boot.rs:42", "worker")).resolves.toEqual({
    relative: "src/boot.rs", absolute: "E:\\project\\src\\boot.rs",
  });
  expect(api.resolve).toHaveBeenCalledExactlyOnceWith("src/boot.rs", "worker");
  expect(api.search).not.toHaveBeenCalled();
});

test("missing basename is searched by exact filename within the same session", async () => {
  api.resolve.mockRejectedValueOnce(new Error("Cited path is unavailable: os error 2"));
  api.search.mockResolvedValue({ files: [{ path: "src/boot.rs" }, { path: "notes/boot.rs.txt" }] });
  await authorizedSourcePath("boot.rs", "worker");
  expect(api.search).toHaveBeenCalledExactlyOnceWith("boot.rs", "worker");
  expect(api.resolve).toHaveBeenLastCalledWith("src/boot.rs", "worker");
});

test("ambiguous filenames and access denials never authorize OS actions", async () => {
  api.resolve.mockRejectedValueOnce(new Error("Cited path is unavailable: os error 2"));
  api.search.mockResolvedValue({ files: [{ path: "src/boot.rs" }, { path: "other/boot.rs" }] });
  await expect(authorizedSourcePath("boot.rs", "worker")).rejects.toThrow("More than one");
  expect(api.resolve).toHaveBeenCalledExactlyOnceWith("boot.rs", "worker");
  vi.clearAllMocks();
  api.resolve.mockRejectedValueOnce(new Error("Access denied (os error 5)"));
  await expect(authorizedSourcePath("boot.rs", "worker")).rejects.toThrow("Access denied");
  expect(api.search).not.toHaveBeenCalled();
});

test("explicit outside-workspace paths resolve without agent folder access or reading contents", async () => {
  api.resolve.mockResolvedValueOnce("E:/foreign/src/App.css");
  await expect(authorizedSourcePath("E:/foreign/src/App.css:467-518", "worker"))
    .resolves.toEqual({ relative: "E:/foreign/src/App.css", absolute: "E:/foreign/src/App.css", additional: true });
  expect(api.resolve).toHaveBeenCalledWith("E:/foreign/src/App.css", "worker");
  api.resolve.mockRejectedValueOnce({ code: "tool_failed", message: "Access is denied. (os error 5)" });
  await expect(authorizedSourcePath("E:/foreign/secrets.txt", "worker"))
    .rejects.toMatchObject({ code: "tool_failed" });
  expect(api.search).not.toHaveBeenCalled();
});
