import { act, createElement } from "react";
import TestRenderer from "react-test-renderer";
import { describe, expect, test } from "bun:test";
import type { CanonicalModel } from "../../models/modelCatalog";
import type { LocalServerStatus } from "../../ipc/modelControl";
import { LocalModelsSection } from "./LocalModelsSection";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const model = {
  key: "local:local:minicpm",
  kind: "local",
  label: "MiniCPM-V-4.7-35B-A3B-Uncensored",
  modelId: "minicpm",
  loadedServerIds: ["local-server"],
  activeSessionCount: 2,
  availability: "loaded",
  favorite: false,
  logoKey: "local",
  providerLabel: "Local",
} as unknown as CanonicalModel;

const localServers = [{
  serverId: "local-server",
  modelId: "minicpm",
  activeOwners: [
    { requestId: "", sessionId: "sess-143", requiredContext: 4096 },
    { requestId: "", sessionId: "sess-145", requiredContext: 4096 },
  ],
}] as LocalServerStatus[];

describe("LocalModelsSection session ownership", () => {
  test("saved selection without a current server slot is not a resident session", async () => {
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(createElement(LocalModelsSection, {
        models: [model],
        localServers: [{ ...localServers[0], activeOwners: [] }],
        sessionLabels: { "sess-145": "Caveman 145", "sess-143": "Caveman 143", "sess-old": "Old chat" },
      }));
    });
    const row = renderer.root.findByProps({ "data-local-model-row": model.key });
    const spans = row.findAllByType("span").map((node) => node.children.join(""));
    expect(spans).toContain("1 server running");
    expect(spans).toContain("0 sessions");
    expect(renderer.root.findAllByProps({ "data-local-model-bound-session": "sess-145" })).toHaveLength(0);
    expect(renderer.root.findAllByProps({ "data-local-model-bound-session": "sess-143" })).toHaveLength(0);
    expect(renderer.root.findAllByProps({ "data-local-model-bound-session": "sess-old" })).toHaveLength(0);
    await act(async () => renderer.unmount());
  });

  test("lists both bound sessions, marks focus, and keeps the unbind target explicit", async () => {
    const unbind: string[] = [];
    const opened: string[] = [];
    const props = (id: string, name: string) => ({
      models: [model],
      localServers,
      sessionLabels: { "sess-143": "Caveman 143", "sess-145": "Caveman 145" },
      focusedSessionId: id,
      onOpenSession: (sessionId: string) => opened.push(sessionId),
      onUnbind: (sessionId: string) => unbind.push(sessionId),
    });
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => { renderer = TestRenderer.create(createElement(LocalModelsSection, props("sess-143", "Caveman 143"))); });
    const row = renderer.root.findByProps({ "data-local-model-row": model.key });
    const spans = row.findAllByType("span").map((node) => node.children.join(""));
    expect(spans).toContain("1 server running");
    expect(spans).toContain("2 sessions");
    const owners = renderer.root.findByProps({ "data-local-model-bound-sessions": model.key });
    expect(owners.findAll((node) => Boolean(node.props["data-local-model-bound-session"]))).toHaveLength(2);
    const openOther = renderer.root.findByProps({ "data-local-model-open-session": "sess-145" });
    expect(openOther.props["aria-label"]).toBe("Open Caveman 145");
    await act(async () => openOther.props.onClick());
    expect(opened).toEqual(["sess-145"]);
    expect(unbind).toEqual([]);
    const action = renderer.root.findByProps({ "data-local-model-unbind": "sess-143" });
    expect(action.props["aria-label"]).toBe("Unbind Caveman 143");
    await act(async () => action.props.onClick());
    expect(unbind).toEqual(["sess-143"]);

    // Focus changed to another pane while Models in Use remains open.
    await act(async () => renderer.update(createElement(LocalModelsSection, props("sess-145", "Caveman 145"))));
    expect(renderer.root.findByProps({ "data-local-model-open-session": "sess-145" }).props["aria-label"]).toBe("Open Caveman 145");
    const nextAction = renderer.root.findByProps({ "data-local-model-unbind": "sess-145" });
    expect(nextAction.props["aria-label"]).toBe("Unbind Caveman 145");
    await act(async () => nextAction.props.onClick());
    expect(unbind).toEqual(["sess-143", "sess-145"]);
    await act(async () => renderer.unmount());
  });

  test("does not infer a target from focus; every bound session has its own action", async () => {
    const unbound: string[] = [];
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(createElement(LocalModelsSection, {
        models: [model],
        localServers,
        sessionLabels: { "sess-143": "Caveman 143", "sess-145": "Caveman 145" },
        focusedSessionId: null,
        onUnbind: (sessionId: string) => unbound.push(sessionId),
      }));
    });
    expect(renderer.root.findAllByProps({ "data-local-model-bound-session": "sess-143" })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ "data-local-model-unbind": "sess-143" })).toHaveLength(1);
    await act(async () => renderer.root.findByProps({ "data-local-model-unbind": "sess-143" }).props.onClick());
    expect(unbound).toEqual(["sess-143"]);
    await act(async () => renderer.unmount());
  });

  test("never offers unbind while that session is generating or another unbind is pending", async () => {
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(createElement(LocalModelsSection, {
        models: [model],
        localServers: [{ ...localServers[0], activeOwners: [
          { requestId: "active-inference", sessionId: "sess-143", requiredContext: 4096 },
          { requestId: "", sessionId: "sess-145", requiredContext: 4096 },
        ] }],
        sessionLabels: { "sess-143": "Caveman 143", "sess-145": "Caveman 145" },
        onUnbind: () => { throw new Error("A disabled control must not be invoked"); },
      }));
    });
    expect(renderer.root.findByProps({ "data-local-model-unbind": "sess-143" }).props.disabled).toBe(true);
    expect(renderer.root.findByProps({ "data-local-model-unbind": "sess-145" }).props.disabled).toBe(false);
    await act(async () => renderer.update(createElement(LocalModelsSection, {
      models: [model],
      localServers,
      sessionLabels: { "sess-143": "Caveman 143", "sess-145": "Caveman 145" },
      pendingUnbindSessionId: "sess-145",
      onUnbind: () => { throw new Error("A disabled control must not be invoked"); },
    })));
    expect(renderer.root.findByProps({ "data-local-model-unbind": "sess-143" }).props.disabled).toBe(true);
    expect(renderer.root.findByProps({ "data-local-model-unbind": "sess-145" }).props.disabled).toBe(true);
    await act(async () => renderer.unmount());
  });

  test("deduplicates persistent slot owners and never lists another model's sessions", async () => {
    const servers = [
      { ...localServers[0], activeOwners: [
        ...localServers[0].activeOwners,
        { requestId: "another-claim", sessionId: "sess-143", requiredContext: 4096 },
      ] },
      { ...localServers[0], serverId: "another-server", modelId: "different", activeOwners: [
        { requestId: "", sessionId: "sess-999", requiredContext: 4096 },
      ] },
    ];
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(createElement(LocalModelsSection, {
        models: [model],
        localServers: servers,
        sessionLabels: { "sess-143": "Caveman 143", "sess-145": "Caveman 145", "sess-999": "Caveman 999" },
      }));
    });
    expect(renderer.root.findAllByProps({ "data-local-model-bound-session": "sess-143" })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ "data-local-model-bound-session": "sess-145" })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ "data-local-model-bound-session": "sess-999" })).toHaveLength(0);
    await act(async () => renderer.unmount());
  });
});
