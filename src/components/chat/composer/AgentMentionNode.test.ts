import { expect, test } from "vitest";
import { createEditor, $getRoot, $createParagraphNode, $createTextNode } from "lexical";
import { AgentMentionNode } from "./AgentMentionNode";
import { registerAgentMentions } from "./ComposerSlashEntityPlugin";

test("valid mentions serialize as complete text, preserve identity and delete atomically", () => {
  const editor = createEditor({ nodes: [AgentMentionNode] });
  const dispose = registerAgentMentions(editor, [{ sessionId: "lisa", displayName: "Lisa 38" }]);
  editor.update(() => $getRoot().append($createParagraphNode().append(
    $createTextNode("Coordinate with @Lisa 38 for this work"),
  )), { discrete: true });
  editor.getEditorState().read(() => {
    expect($getRoot().getTextContent()).toBe("Coordinate with @Lisa 38 for this work");
    const nodes = $getRoot().getFirstChildOrThrow().getChildren();
    const mention = nodes.find((node) => node instanceof AgentMentionNode) as AgentMentionNode;
    expect(mention.isToken()).toBe(true);
    expect(mention.exportJSON().sessionId).toBe("lisa");
    expect(mention.exportJSON().text).toBe("@Lisa 38");
  });
  editor.update(() => {
    const paragraph = $getRoot().getFirstChildOrThrow();
    paragraph.getChildren().find((node) => node instanceof AgentMentionNode)!.remove();
  }, { discrete: true });
  editor.getEditorState().read(() => expect($getRoot().getTextContent()).toBe("Coordinate with  for this work"));
  dispose();
});

test("name-only and nonexistent numbers remain plain text", () => {
  const editor = createEditor({ nodes: [AgentMentionNode] });
  registerAgentMentions(editor, [{ sessionId: "lisa", displayName: "Lisa 38" }]);
  editor.update(() => $getRoot().append($createParagraphNode().append($createTextNode("@Lisa and @Lisa 39"))), { discrete: true });
  editor.getEditorState().read(() => {
    expect($getRoot().getTextContent()).toBe("@Lisa and @Lisa 39");
    expect($getRoot().getFirstChildOrThrow().getChildren().some((node) => node instanceof AgentMentionNode)).toBe(false);
  });
});

test("appending another digit invalidates a completed shorter mention", () => {
  const editor = createEditor({ nodes: [AgentMentionNode] });
  registerAgentMentions(editor, [{ sessionId: "lisa", displayName: "Lisa 38" }]);
  editor.update(() => $getRoot().append($createParagraphNode().append($createTextNode("@Lisa 38"))), { discrete: true });
  editor.update(() => $getRoot().getFirstChildOrThrow().append($createTextNode("0")), { discrete: true });
  editor.getEditorState().read(() => {
    expect($getRoot().getTextContent()).toBe("@Lisa 380");
    expect($getRoot().getFirstChildOrThrow().getChildren().some((node) => node instanceof AgentMentionNode)).toBe(false);
  });
});
