import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { Dropdown, MultiDropdown } from "./Dropdown";

vi.mock("framer-motion", () => ({
  AnimatePresence: ({ children }: { children: unknown }) => children,
}));

vi.mock("./PopMotion", async () => {
  const React = await import("react");
  return {
    PopMotion: ({ children, ...props }: { children: React.ReactNode; [key: string]: unknown }) =>
      React.createElement("div", props, children),
  };
});

function keyEvent(key: string) {
  return {
    key,
    preventDefault: vi.fn(),
    stopPropagation: vi.fn(),
  };
}

const options = [
  { value: "alpha", label: "Alpha" },
  { value: "beta", label: "Beta", disabled: true },
  { value: "gamma", label: "Gamma" },
] as const;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("document", {
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("Dropdown accessibility", () => {
  test("uses listbox semantics and supports keyboard focus navigation", async () => {
    const focused: string[] = [];
    let renderer!: ReactTestRenderer;
    await act(async () => {
      renderer = create(
        <Dropdown value="alpha" options={[...options]} onChange={() => undefined} />,
        {
          createNodeMock: (element) => {
            if (element.type !== "button") return {};
            const name = element.props.role === "option" ? String(element.props.children) : "trigger";
            return { focus: () => focused.push(name) };
          },
        },
      );
    });

    const trigger = renderer.root.findAllByType("button")[0];
    expect(trigger.props["aria-haspopup"]).toBe("listbox");
    expect(trigger.props["aria-expanded"]).toBe(false);
    expect(trigger.props["aria-controls"]).toBeTruthy();
    expect(trigger.props.className).toContain("focus-visible:ring-2");

    await act(async () => {
      trigger.props.onKeyDown(keyEvent("ArrowDown"));
    });

    const listbox = renderer.root.findByProps({ role: "listbox" });
    expect(listbox.props.id).toBe(trigger.props["aria-controls"]);
    const optionButtons = renderer.root.findAllByProps({ role: "option" });
    expect(optionButtons.map((option) => option.props["aria-selected"])).toEqual([true, false, false]);
    expect(focused.at(-1)).toBe("Alpha");

    await act(async () => {
      optionButtons[0].props.onKeyDown(keyEvent("ArrowDown"));
    });
    expect(focused.at(-1)).toBe("Gamma");

    await act(async () => {
      optionButtons[2].props.onKeyDown(keyEvent("Home"));
    });
    expect(focused.at(-1)).toBe("Alpha");

    await act(async () => {
      optionButtons[0].props.onKeyDown(keyEvent("End"));
    });
    expect(focused.at(-1)).toBe("Gamma");

    await act(async () => {
      optionButtons[2].props.onKeyDown(keyEvent("Escape"));
    });
    expect(focused.at(-1)).toBe("trigger");
    expect(renderer.root.findAllByProps({ role: "listbox" })).toHaveLength(0);
    expect(renderer.root.findAllByType("button")[0].props["aria-expanded"]).toBe(false);
  });

  test("labels the shared dropdown trigger for form controls without native selects", async () => {
    let renderer!: ReactTestRenderer;
    await act(async () => {
      renderer = create(<Dropdown ariaLabel="Model 1 reasoning" value="alpha" options={[...options]} onChange={() => undefined} />);
    });
    const trigger = renderer.root.findByProps({ "aria-label": "Model 1 reasoning" });
    expect(trigger.type).toBe("button");
    expect(trigger.props["aria-haspopup"]).toBe("listbox");
    expect(renderer.root.findAllByType("select")).toHaveLength(0);
  });

  test("multi-select exposes a multiselect listbox without changing its API", async () => {
    const onChange = vi.fn();
    let renderer!: ReactTestRenderer;
    await act(async () => {
      renderer = create(
        <MultiDropdown values={["alpha"]} options={[...options]} onChange={onChange} />,
      );
    });

    const trigger = renderer.root.findAllByType("button")[0];
    expect(trigger.props["aria-haspopup"]).toBe("listbox");
    await act(async () => {
      trigger.props.onClick();
    });

    const listbox = renderer.root.findByProps({ role: "listbox" });
    expect(listbox.props["aria-multiselectable"]).toBe("true");
    const optionButtons = renderer.root.findAllByProps({ role: "option" });
    expect(optionButtons[0].props["aria-selected"]).toBe(true);
    expect(optionButtons[2].props["aria-selected"]).toBe(false);

    await act(async () => {
      optionButtons[2].props.onClick();
    });
    expect(onChange).toHaveBeenCalledWith(["alpha", "gamma"]);
    expect(renderer.root.findByProps({ role: "listbox" })).toBeTruthy();
  });
});
