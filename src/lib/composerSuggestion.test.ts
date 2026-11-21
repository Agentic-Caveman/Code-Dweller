import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { ChatComposerEditor, COMPOSER_MAX_VISIBLE_LINES } from "../components/chat/composer/ChatComposerEditor";
import {
  COMPOSER_SUGGESTION_INSTRUCTION,
  composerSuggestionInstruction,
  createComposerSuggestionFilter,
  extractComposerSuggestion,
  isUserOwnedComposerTurn,
  stripComposerSuggestionBlocks,
  SUGGESTION_OPEN,
  SUGGESTION_CLOSE,
} from "./composerSuggestion";
import { useComposerSuggestionStore } from "../stores/composerSuggestionStore";
import { useComposerDraftStore } from "../stores/composerDraftStore";

const footer = `\n${SUGGESTION_OPEN}Run the full tests and verify the composer controls.${SUGGESTION_CLOSE}`;

describe("composer suggestions from the existing final response", () => {
  test("uses a stable optional final-answer instruction, not an additional inference", () => {
    expect(COMPOSER_SUGGESTION_INSTRUCTION).toContain("FINAL user-facing answer");
    expect(COMPOSER_SUGGESTION_INSTRUCTION).toContain("If no worthwhile follow-up exists, omit");
    expect(COMPOSER_SUGGESTION_INSTRUCTION).toContain("suggested next message for the USER");
  });

  test("disabled suggestions append no instruction, while the default-on option retains it", () => {
    expect(composerSuggestionInstruction(true)).toBe(COMPOSER_SUGGESTION_INSTRUCTION);
    expect(composerSuggestionInstruction(false)).toBe("");
  });

  test("extracts only a complete final footer and bounds the suggested text", () => {
    expect(extractComposerSuggestion("Regression tests passed." + footer))
      .toBe("Run the full tests and verify the composer controls.");
    expect(extractComposerSuggestion("Done." + footer + "\nMore answer text")).toBeNull();
    expect(extractComposerSuggestion("Done.\n" + SUGGESTION_OPEN + "unfinished")).toBeNull();
    expect(extractComposerSuggestion("Done.\n" + SUGGESTION_OPEN + "short" + SUGGESTION_CLOSE)).toBeNull();
    expect(extractComposerSuggestion("Done." + footer.replace("Run the full tests and verify the composer controls.", "x".repeat(241)))).toBeNull();
  });

  test("scrubs footer delimiters and text across arbitrarily split streaming tokens", () => {
    const full = "Regression tests passed." + footer;
    for (const size of [1, 2, 3, 7, 29, 999]) {
      const filter = createComposerSuggestionFilter();
      let visible = "";
      for (let i = 0; i < full.length; i += size) {
        visible += filter.push(full.slice(i, i + size));
        expect(visible).not.toContain(SUGGESTION_OPEN);
        expect(visible).not.toContain("Run the full tests");
      }
      visible += filter.finish();
      expect(visible).toBe("Regression tests passed.\n");
    }
    expect(stripComposerSuggestionBlocks(full)).toBe("Regression tests passed.");
    expect(stripComposerSuggestionBlocks("Done.\n" + SUGGESTION_OPEN + "incomplete")).toBe("Done.");
    expect(stripComposerSuggestionBlocks("Done.\n⟦COMPOSER")).toBe("Done.");
  });

  test("does not lose normal content after an earlier pass's metadata footer", () => {
    const filter = createComposerSuggestionFilter();
    let visible = filter.push("Pass 1." + footer.slice(0, 3));
    visible += filter.push(footer.slice(3) + "\nFinal answer.");
    visible += filter.finish();
    expect(visible.replace(/\n+/g, "\n")).toBe("Pass 1.\nFinal answer.");
    filter.reset();
    expect(filter.push("A recovered pass.")).toBe("A recovered pass.");
  });

  test("an incomplete opening delimiter is never shown on cancellation", () => {
    const filter = createComposerSuggestionFilter();
    expect(filter.push("Answer.\n⟦COMPOSER")).toBe("Answer.\n");
    expect(filter.finish()).toBe("");
  });

  test("suggestion state is session-owned, ephemeral, and dismissible", () => {
    useComposerSuggestionStore.setState({ bySession: {} });
    useComposerSuggestionStore.getState().publish("A", "answer-A", "Review the completed diff");
    useComposerSuggestionStore.getState().publish("B", "answer-B", "Run the test suite");
    useComposerSuggestionStore.getState().dismiss("A");
    expect(useComposerSuggestionStore.getState().bySession.A).toBeUndefined();
    expect(useComposerSuggestionStore.getState().bySession.B?.text).toBe("Run the test suite");
  });

  test("typing temporarily hides the suggestion; deleting typed text reveals it again", () => {
    const app = readFileSync("src/App.tsx", "utf8");
    const changeHandler = app.split("const handleComposerChange = useCallback((")[1]
      ?.split("const handleKeyDownRef")[0] ?? "";
    expect(app).toContain("draft.length === 0 && !hasStagedCommands");
    expect(changeHandler).toContain("setDraft(text)");
    expect(changeHandler).not.toContain(".dismiss(");

    useComposerSuggestionStore.setState({ bySession: {} });
    useComposerSuggestionStore.getState().publish("test-session", "response-1", "Review the completed diff");
    const visibleSuggestion = (draft: string) => draft.length === 0
      ? useComposerSuggestionStore.getState().bySession["test-session"]?.text ?? null
      : null;
    expect(visibleSuggestion("")).toBe("Review the completed diff");
    expect(visibleSuggestion("Something else")).toBeNull();
    expect(visibleSuggestion("")).toBe("Review the completed diff");
    useComposerSuggestionStore.getState().dismiss("test-session");
    expect(visibleSuggestion("")).toBeNull();
  });

  test("a long suggestion grows the composer like multiline typed text, remains muted and never enters the editable draft", () => {
    const longSuggestion = "Would you like me to dive deeper into trench warfare, the Russian Revolution, " +
      "or how the Treaty of Versailles shaped interwar politics?";
    const markup = renderToStaticMarkup(createElement(ChatComposerEditor, {
      value: "",
      placeholder: "",
      suggestion: longSuggestion,
      slashCommands: [],
      extensionEntries: [],
      stagedInvocations: [],
      onChange: () => undefined,
      onKeyDown: () => undefined,
      onDrop: () => undefined,
      onDragOver: () => undefined,
    }));
    expect(markup).toContain('data-composer-ghost-suggestion="true"');
    expect(markup).toContain(longSuggestion);
    expect(markup).toContain("whitespace-pre-wrap break-words");
    expect(markup).toContain("opacity-40");
    expect(markup).toContain("min-h-[46px]");
    expect(markup).toContain(`max-height:${1.45 * COMPOSER_MAX_VISIBLE_LINES}em`);
    // Unlike the old absolute Lexical placeholder, this text participates in
    // normal layout. Only the empty contenteditable overlays it; the displayed
    // suggestion is neither editable nor submitted as message text.
    const ghost = markup.split('data-composer-ghost-suggestion="true"')[1]?.split("</div>")[0] ?? "";
    expect(ghost).not.toContain("absolute");
    expect(ghost).toContain('aria-hidden="true"');
    const editable = markup.split('contentEditable="true"')[0]?.split('<div').at(-1) ?? "";
    expect(editable).toContain("absolute inset-0 h-full");
    expect(editable).not.toContain(longSuggestion);
  });

  test("after typing and deleting, the suggestion returns independently of Lexical's placeholder state", () => {
    const suggestion = "Explore the next step in greater detail";
    const render = (value: string) => renderToStaticMarkup(createElement(ChatComposerEditor, {
      value,
      placeholder: "",
      suggestion,
      slashCommands: [],
      extensionEntries: [],
      stagedInvocations: [],
      onChange: () => undefined,
      onKeyDown: () => undefined,
      onDrop: () => undefined,
      onDragOver: () => undefined,
    }));
    expect(render("")).toContain('data-composer-ghost-suggestion="true"');
    expect(render("something else")).not.toContain('data-composer-ghost-suggestion="true"');
    expect(render("")).toContain('data-composer-ghost-suggestion="true"');
    expect(render("")).toContain(suggestion);
  });

  test("Tab and plain Right Arrow accept suggestions without a floating shortcut hint", () => {
    const app = readFileSync("src/App.tsx", "utf8");
    const editor = readFileSync("src/components/chat/composer/ChatComposerEditor.tsx", "utf8");
    const keyHandler = app.split("const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {")[1]
      ?.split("const insertDraftText")[0] ?? "";
    expect(keyHandler).toContain('event.key === "Tab" || event.key === "ArrowRight"');
    expect(keyHandler).toContain("!event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey");
    expect(keyHandler).toContain("event.preventDefault()");
    expect(keyHandler).toContain("setDraft(composerSuggestion)");
    const acceptBranch = keyHandler.split("if (composerSuggestion &&")[1]
      ?.split('if (composerSuggestion && event.key === "Escape")')[0] ?? "";
    // Regression: acceptance formerly deleted the session's suggestion.
    // A ghost shown once could never reappear after its accepted text was
    // erased, despite all the rendering tests continuing to pass.
    expect(acceptBranch).not.toContain(".dismiss(");
    expect(editor).not.toContain("data-composer-suggestion-hint");
    expect(editor).not.toContain("Tab to use");
    expect(editor).not.toContain("Esc to dismiss");
  });

  test("accepting with Tab then deleting the accepted text restores the same muted suggestion", () => {
    const sessionId = "test-accept-delete-restore";
    const suggestion = "Would you like to dive deeper into trench warfare and the Treaty of Versailles?";
    const suggestions = useComposerSuggestionStore.getState();
    const drafts = useComposerDraftStore.getState();
    suggestions.publish(sessionId, "assistant-1", suggestion);

    // Tab/Right Arrow copies into the draft instead of consuming the source.
    const accepted = useComposerSuggestionStore.getState().bySession[sessionId]?.text;
    expect(accepted).toBe(suggestion);
    drafts.setDraftText(sessionId, accepted!);
    expect(useComposerDraftStore.getState().draftFor(sessionId).text).toBe(suggestion);
    expect(useComposerSuggestionStore.getState().bySession[sessionId]?.text).toBe(suggestion);

    // Once the user deletes the accepted text, the unchanged session-owned
    // suggestion is again eligible for the non-editable ghost layer.
    drafts.setDraftText(sessionId, "");
    const emptyDraft = useComposerDraftStore.getState().draftFor(sessionId).text;
    const restored = emptyDraft.length === 0
      ? useComposerSuggestionStore.getState().bySession[sessionId]?.text ?? null
      : null;
    expect(restored).toBe(suggestion);
    const markup = renderToStaticMarkup(createElement(ChatComposerEditor, {
      value: emptyDraft,
      placeholder: "",
      suggestion: restored,
      slashCommands: [],
      extensionEntries: [],
      stagedInvocations: [],
      onChange: () => undefined,
      onKeyDown: () => undefined,
      onDrop: () => undefined,
      onDragOver: () => undefined,
    }));
    expect(markup).toContain('data-composer-ghost-suggestion="true"');
    expect(markup).toContain(suggestion);

    suggestions.dismiss(sessionId);
    drafts.clearDraft(sessionId);
  });

  test("automatic workflow turns and quota retries cannot replace a user-owned suggestion", () => {
    useComposerSuggestionStore.setState({ bySession: {} });
    useComposerSuggestionStore.getState().publish("A", "user-answer", "Review the regression tests");
    expect(isUserOwnedComposerTurn(false, false)).toBe(true);
    expect(isUserOwnedComposerTurn(true, false)).toBe(false);
    expect(isUserOwnedComposerTurn(false, true)).toBe(false);
    for (const [nonHuman, retry] of [[true, false], [false, true]]) {
      if (isUserOwnedComposerTurn(nonHuman, retry)) {
        useComposerSuggestionStore.getState().dismiss("A");
      }
    }
    expect(useComposerSuggestionStore.getState().bySession.A?.text).toBe("Review the regression tests");
  });
});
