import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { beforeEach, describe, expect, test, vi } from "vitest";
import { ContributionIssueModal } from "./ContributionIssueModal";

const ipc = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("../diagnostics/transitionInstrumentation", () => ({ invoke: ipc.invoke }));
let renderer: ReactTestRenderer;

async function mount() {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  await act(async () => {
    renderer = create(<ContributionIssueModal sessionId="issue-session" onClose={vi.fn()} />, {
      createNodeMock: (element) => element.type === "dialog" ? { showModal() {}, close() {} } : null,
    });
  });
}
async function change(key: string, value: string) {
  await act(async () => {
    renderer.root.findByProps({ [key]: true }).props.onChange({ currentTarget: { value } });
  });
}
async function approve() {
  await act(async () => {
    renderer.root.findByProps({ "data-issue-approve": true }).props.onChange({
      currentTarget: { checked: true },
    });
  });
}
const submit = () => renderer.root.findByProps({ "data-issue-submit": true });

describe("Code Dweller issue publication", () => {
  beforeEach(() => {
    vi.resetAllMocks();
    ipc.invoke.mockImplementation(async (command: string) => {
      if (command === "secret_detect_text") return { hadSecrets: false };
      if (command === "github_create_issue") return { url: "https://github.com/owner/code-dweller/issues/12", repository: "owner/code-dweller" };
      throw new Error("Unexpected command");
    });
  });

  test("requires exact destination and full payload review; edits revoke consent", async () => {
    await mount();
    await change("data-issue-repository", "owner/code-dweller");
    await change("data-issue-title", "Bug in background tasks");
    await change("data-issue-body", "## Summary\nCommand finished but task remains running");
    expect(submit().props.disabled).toBe(true);
    await approve();
    expect(submit().props.disabled).toBe(false);
    await change("data-issue-body", "Updated report");
    expect(submit().props.disabled).toBe(true);
    expect(ipc.invoke).not.toHaveBeenCalled();
  });

  test("publishes reviewed payload only after explicit approval and a clean secret scan", async () => {
    await mount();
    await change("data-issue-repository", "owner/code-dweller");
    await change("data-issue-title", "Task state bug");
    await change("data-issue-body", "A reproducible issue description");
    await approve();
    await act(async () => submit().props.onClick());
    expect(ipc.invoke).toHaveBeenCalledWith("github_create_issue", {
      sessionId: "issue-session", repository: "owner/code-dweller",
      title: "Task state bug", body: "A reproducible issue description",
    });
    expect(renderer.root.findByProps({ "data-issue-published": true }).children.join(""))
      .toContain("https://github.com/owner/code-dweller/issues/12");
  });

  test("secret scan failure stops publication", async () => {
    ipc.invoke.mockImplementation(async (command: string) => {
      if (command === "secret_detect_text") return { hadSecrets: true };
      throw new Error("Must not publish");
    });
    await mount();
    await change("data-issue-repository", "owner/code-dweller");
    await change("data-issue-title", "Task state bug");
    await change("data-issue-body", "Sensitive content");
    await approve();
    await act(async () => submit().props.onClick());
    expect(ipc.invoke).not.toHaveBeenCalledWith("github_create_issue", expect.anything());
    expect(renderer.root.findAllByProps({ role: "alert" }).length).toBeGreaterThan(0);
  });

  test("a multiline title or an empty body cannot be approved", async () => {
    await mount();
    await change("data-issue-repository", "owner/code-dweller");
    await change("data-issue-title", "Line one\nLine two");
    await change("data-issue-body", "A valid issue");
    expect(renderer.root.findByProps({ "data-issue-approve": true }).props.disabled).toBe(true);
    await change("data-issue-title", "Valid title");
    await change("data-issue-body", "");
    expect(renderer.root.findByProps({ "data-issue-approve": true }).props.disabled).toBe(true);
    expect(ipc.invoke).not.toHaveBeenCalled();
  });
});
