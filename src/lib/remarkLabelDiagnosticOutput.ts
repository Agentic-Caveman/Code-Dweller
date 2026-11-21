interface MarkdownNode {
  type: string;
  lang?: string | null;
  value?: string;
  children?: MarkdownNode[];
}

/** Give unmistakable untyped test failures their own presentation.
 * Operates only on the rendered Markdown AST, not the saved transcript.
 * Explicit programming-language fences retain their declared language.
 */
export function remarkLabelDiagnosticOutput() {
  return (tree: MarkdownNode) => {
    const visit = (node: MarkdownNode) => {
      if (node.type === "code" && (!node.lang || /^(?:text|plaintext|plain)$/i.test(node.lang))
        && typeof node.value === "string"
        && (
          /assertion [`'"]?left\s*==\s*right[`'"]? failed/i.test(node.value)
          || /called [`'"]?Result::unwrap_err\(\)[`'"]? on an [`'"]?Ok[`'"]? value/i.test(node.value)
          || /^test result: FAILED\b/m.test(node.value)
        )) {
        node.lang = "test-output";
      }
      node.children?.forEach(visit);
    };
    visit(tree);
  };
}
