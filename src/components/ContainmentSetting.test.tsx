import { create, act } from "react-test-renderer";
import { describe, expect, test, vi } from "vitest";
import { ContainmentSetting, CONTAINMENT_SETTING_COPY } from "./ContainmentSetting";

describe("ContainmentSetting", () => {
  test("renders the containment toggle off when no setting is stored", async () => {
    const onChange = vi.fn();
    let renderer: ReturnType<typeof create>;
    await act(async () => {
      renderer = create(<ContainmentSetting state={null} busy={false} onChange={onChange} />);
    });
    const inputs = renderer!.root.findAllByType("input");
    expect(inputs).toHaveLength(1);
    expect(inputs[0].props["data-containment-control"]).toBe("restricted-execution");
    expect(inputs[0].props.checked).toBe(false);
    expect(inputs[0].props.disabled).toBe(true);
  });

  test.each([false, true])(
    "reflects the stored enabled=%s state and reports a change",
    async (enabled) => {
      const onChange = vi.fn();
      let renderer: ReturnType<typeof create>;
      await act(async () => {
        renderer = create(
          <ContainmentSetting
            state={{ schema: 1, enabled, revision: 3, updatedAt: null }}
            busy={false}
            onChange={onChange}
          />,
        );
      });
      const input = renderer!.root.findAllByType("input")[0];
      expect(input.props.checked).toBe(enabled);
      expect(input.props.disabled).toBe(false);

      await act(async () => {
        input.props.onChange({ currentTarget: { checked: !enabled } });
      });
      expect(onChange).toHaveBeenCalledWith(!enabled);
    },
  );

  test("is busy-disabled while the setting is being written", async () => {
    let renderer: ReturnType<typeof create>;
    await act(async () => {
      renderer = create(
        <ContainmentSetting
          state={{ schema: 1, enabled: true, revision: 1, updatedAt: null }}
          busy
          onChange={() => undefined}
        />,
      );
    });
    expect(renderer!.root.findAllByType("input")[0].props.disabled).toBe(true);
  });

  test("explains that containment is a different control from workspace isolation", async () => {
    let renderer: ReturnType<typeof create>;
    await act(async () => {
      renderer = create(
        <ContainmentSetting
          state={{ schema: 1, enabled: false, revision: 1, updatedAt: null }}
          busy={false}
          onChange={() => undefined}
        />,
      );
    });
    expect(CONTAINMENT_SETTING_COPY.note).toContain("not the workspace isolation setting");
    const notes = renderer!.root.findAllByProps({
      "data-containment-separation-note": true,
    });
    expect(notes).toHaveLength(1);
    expect(String(notes[0].props.children)).toContain("isolation");
  });
});
