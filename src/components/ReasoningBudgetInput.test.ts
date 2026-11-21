import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import TestRenderer, { act } from "react-test-renderer";
import { ReasoningBudgetInput } from "./ReasoningBudgetInput";

const budget = { min: 128, max: 32768, dynamic: -1, disable: 0 };

describe("ReasoningBudgetInput (native_budget numeric control)", () => {
  test("renders a number input with the provider's documented bounds — never a level menu", async () => {
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(
        createElement(ReasoningBudgetInput, {
          role: "caveman",
          budget,
          selectedValue: "4096",
          commit: () => {},
        }),
      );
    });
    const input = renderer.root.findByProps({ "data-reasoning-budget-input": "caveman" });
    expect(input.props.type).toBe("number");
    expect(input.props.min).toBe(128);
    expect(input.props.max).toBe(32768);
    expect(input.props.step).toBe(1);
    expect(input.props.defaultValue).toBe("4096");
    // The only rendered control is the numeric input plus its range hint.
    const html = renderToStaticMarkup(
      createElement(ReasoningBudgetInput, {
        role: "caveman",
        budget,
        selectedValue: "4096",
        commit: () => {},
      }),
    );
    expect(html).toContain('type="number"');
    expect(html).toContain("128-32768 tokens · -1 = dynamic · 0 = disabled");
    expect(html).not.toContain("<select");
    expect(html).not.toContain("menuitemradio");
  });

  test("an unset or cleared selection renders without any default value", () => {
    const html = renderToStaticMarkup(
      createElement(ReasoningBudgetInput, {
        role: "caveman",
        budget,
        selectedValue: "",
        commit: () => {},
      }),
    );
    expect(html).not.toContain('value="4096"');
    expect(html).not.toContain('value="2048"');
    expect(html).not.toContain('value="0"');
    // The provider range is still advertised so the user can type into it.
    expect(html).toContain("128-32768 tokens");
  });

  test("commits the raw entered text verbatim on blur and Enter", async () => {
    const commits: string[] = [];
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(
        createElement(ReasoningBudgetInput, {
          role: "subagent",
          budget,
          selectedValue: "",
          commit: (raw) => commits.push(raw),
        }),
      );
    });
    const input = renderer.root.findByProps({ "data-reasoning-budget-input": "subagent" });
    await act(async () => {
      input.props.onBlur({ currentTarget: { value: "8192" } });
    });
    expect(commits).toEqual(["8192"]);
    let prevented = false;
    await act(async () => {
      input.props.onKeyDown({
        key: "Enter",
        currentTarget: { value: "8192" },
        preventDefault: () => {
          prevented = true;
        },
      });
    });
    expect(prevented).toBe(true);
    // Both commits carry the raw field content verbatim; nothing is coerced.
    expect(commits).toEqual(["8192", "8192"]);
    // The last commit is the raw field content: validation and no-default
    // behaviour live in the caller's selection state, never in a silent
    // substitution here.
  });
});
