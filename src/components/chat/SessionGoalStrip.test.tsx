import { act, createElement } from "react";
import TestRenderer from "react-test-renderer";
import { describe, expect, test } from "bun:test";
import { SessionGoalStrip } from "./SessionGoalStrip";
import { setGoalPaused, startGoalTimer } from "../../lib/sessionGoalTimer";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

describe("compact session goal controls", () => {
  test("one strip renders the elapsed timer and operates without sending chat messages", async () => {
    const actions: string[] = [];
    const timer = startGoalTimer(Date.now() - 65_000);
    const props = {
      goal: "finish the LSP integration",
      timer,
      onEdit: async (goal: string) => { actions.push(`edit:${goal}`); },
      onPause: async (paused: boolean) => { actions.push(`pause:${paused}`); },
      onRemove: async () => { actions.push("remove"); },
    };
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => { view = TestRenderer.create(createElement(SessionGoalStrip, props)); });
    expect(view.root.findByProps({ "data-goal-elapsed": true }).children.join("")).toMatch(/^1:0[5-9]$/);
    expect(view.root.findByProps({ "data-session-goal-strip": true }).props["data-goal-paused"]).toBe(false);
    await act(async () => { view.root.findByProps({ "aria-label": "Pause goal" }).props.onClick(); });
    expect(actions).toContain("pause:true");
    await act(async () => { view.update(createElement(SessionGoalStrip, {
      ...props, timer: setGoalPaused(timer, true),
    })); });
    expect(view.root.findByProps({ "data-session-goal-strip": true }).props["data-goal-paused"]).toBe(true);
    await act(async () => { view.root.findByProps({ "aria-label": "Resume goal" }).props.onClick(); });
    expect(actions).toContain("pause:false");
    await act(async () => { view.root.findByProps({ "aria-label": "Edit goal" }).props.onClick(); });
    await act(async () => { view.root.findByProps({ "aria-label": "Edit session goal" }).props.onChange({
      currentTarget: { value: "ship the LSP integration" },
    }); });
    await act(async () => { view.root.findByType("form").props.onSubmit({ preventDefault() {} }); });
    expect(actions).toContain("edit:ship the LSP integration");
    await act(async () => { view.root.findByProps({ "aria-label": "Remove goal" }).props.onClick(); });
    expect(actions).toContain("remove");
    await act(async () => view.unmount());
  });
});
