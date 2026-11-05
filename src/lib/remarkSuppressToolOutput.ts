import { isToolOutputPayload } from "./chatMarkdown";

interface AstNode {
  type: string;
  lang?: string;
  value?: string;
  children?: AstNode[];
  [key: string]: unknown;
}

/**
 * Remark plugin that inspects fenced code nodes, and replaces serialized tool output
 * payloads (matching instructionBoundary or contentRole sentinels in JSON code blocks)
 * with an ordinary paragraph AST node containing safe placeholder text before presentation.
 */
export function remarkSuppressToolOutput() {
  return (tree: AstNode) => {
    function walk(node: AstNode) {
      if (!node || typeof node !== "object") return;
      if (Array.isArray(node.children)) {
        for (let i = 0; i < node.children.length; i++) {
          const child = node.children[i];
          if (
            child &&
            child.type === "code" &&
            child.lang === "json" &&
            typeof child.value === "string" &&
            isToolOutputPayload(child.value)
          ) {
            node.children[i] = {
              type: "paragraph",
              children: [
                {
                  type: "text",
                  value: "Tool result — see the tool timeline above for details.",
                },
              ],
            };
          } else if (child) {
            walk(child);
          }
        }
      }
    }
    walk(tree);
  };
}
