import { expect, test } from "vitest";
import { $createParagraphNode, $createTextNode, $getRoot, createEditor } from "lexical";
import { ExtensionInvocationNode } from "./ExtensionInvocationNode";
import { registerExtensionInvocations } from "./ComposerSlashEntityPlugin";

test("an extension invocation remains one atomic token with its registry identity", () => {
  const editor = createEditor({ nodes: [ExtensionInvocationNode] });
  editor.update(() => {
    $getRoot().append($createParagraphNode().append(new ExtensionInvocationNode({
      id: "quality:checklist",
      kind: "skill",
      namespace: "quality",
      name: "checklist",
      tokenText: "$quality:checklist",
      digest: "sha256:abc",
      registryRevision: 9,
      invocationId: "selection-1",
      start: 0,
      end: 18,
    })));
  }, { discrete: true });

  editor.getEditorState().read(() => {
    expect($getRoot().getTextContent()).toBe("$quality:checklist");
    const node = $getRoot().getFirstChildOrThrow().getFirstChildOrThrow() as ExtensionInvocationNode;
    expect(node.isToken()).toBe(true);
    expect(node.exportJSON()).toMatchObject({
      id: "quality:checklist",
      kind: "skill",
      digest: "sha256:abc",
      registryRevision: 9,
      invocationId: "selection-1",
    });
  });
});

test("complete pasted skill tokens resolve to the selected registry entry", () => {
  const entry = {
    id: "quality:review",
    kind: "skill" as const,
    namespace: "quality",
    origin: "plugin",
    ownerPluginId: "quality",
    sourceUri: "https://example.test/quality",
    sourceRevision: "abc123",
    packagePath: "skills/review/SKILL.md",
    version: "1.0.0",
    enabled: true,
    valid: true,
    diagnostics: [],
    digest: "sha256:abc",
    registryRevision: 9,
    description: "Review changes",
    disableModelInvocation: false,
    argumentHint: null,
  };
  const editor = createEditor({ nodes: [ExtensionInvocationNode] });
  const unregister = registerExtensionInvocations(editor, [entry]);
  editor.update(() => $getRoot().append($createParagraphNode().append(
    $createTextNode("please apply $quality:review to this change"),
  )), { discrete: true });

  editor.getEditorState().read(() => {
    expect($getRoot().getTextContent()).toBe("please apply $quality:review to this change");
    const invocation = $getRoot().getFirstChildOrThrow().getChildren()
      .find((node) => node instanceof ExtensionInvocationNode) as ExtensionInvocationNode;
    expect(invocation.exportJSON()).toMatchObject({
      id: "quality:review",
      digest: "sha256:abc",
      registryRevision: 9,
      invocationId: expect.any(String),
    });
  });
  unregister();
});

test("the short duplicate-name skill token resolves to the full namespaced registry identity", () => {
  const entry = {
    id: "i-have-adhd:i-have-adhd", kind: "skill" as const,
    namespace: "i-have-adhd", origin: "plugin", ownerPluginId: "i-have-adhd",
    sourceUri: "local", sourceRevision: null, packagePath: "skills/i-have-adhd/SKILL.md",
    version: "0.4.1", enabled: true, valid: true, diagnostics: [], digest: "sha256:abc",
    registryRevision: 9, description: "Reader skill", disableModelInvocation: false,
    argumentHint: null,
  };
  const editor = createEditor({ nodes: [ExtensionInvocationNode] });
  const unregister = registerExtensionInvocations(editor, [entry]);
  editor.update(() => $getRoot().append($createParagraphNode().append($createTextNode("$i-have-adhd "))), { discrete: true });
  editor.getEditorState().read(() => {
    const invocation = $getRoot().getFirstChildOrThrow().getFirstChildOrThrow() as ExtensionInvocationNode;
    expect(invocation).toBeInstanceOf(ExtensionInvocationNode);
    expect(invocation.getTextContent()).toBe("$i-have-adhd");
    expect(invocation.exportJSON()).toMatchObject({id: entry.id, namespace: entry.namespace});
  });
  unregister();
});
