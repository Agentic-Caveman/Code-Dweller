import { create, act } from "react-test-renderer";
import { describe, expect, test, vi } from "vitest";
import { WorkspaceIsolationControls } from "./WorkspaceIsolationControls";

describe("WorkspaceIsolationControls", () => {
  test.each([
    [false, false],
    [false, true],
    [true, false],
    [true, true],
  ] as const)("operates the two live controls from %s/%s", async (main, subagents) => {
    const onChange = vi.fn();
    let renderer: ReturnType<typeof create>;
    await act(async () => {
      renderer = create(
        <WorkspaceIsolationControls
          policy={{ isolateMainAgent: main, isolateMutatingSubagents: subagents }}
          busy={false}
          bound={false}
          onChange={onChange}
        />,
      );
    });

    const inputs = renderer!.root.findAllByType("input");
    expect(inputs).toHaveLength(2);
    expect(inputs[0].props["data-workspace-control"]).toBe("isolate-main");
    expect(inputs[1].props["data-workspace-control"]).toBe("isolate-subagents");

    await act(async () => {
      inputs[0].props.onChange({ currentTarget: { checked: !main } });
      inputs[1].props.onChange({ currentTarget: { checked: !subagents } });
    });
    expect(onChange).toHaveBeenNthCalledWith(1, "isolateMainAgent", !main);
    expect(onChange).toHaveBeenNthCalledWith(2, "isolateMutatingSubagents", !subagents);
  });

  test("bound controls are disabled", async () => {
    let renderer: ReturnType<typeof create>;
    await act(async () => {
      renderer = create(
        <WorkspaceIsolationControls
          policy={{ isolateMainAgent: false, isolateMutatingSubagents: true }}
          busy={false}
          bound
          onChange={() => undefined}
        />,
      );
    });
    expect(renderer!.root.findAllByType("input").every((input) => input.props.disabled)).toBe(true);
  });
});
