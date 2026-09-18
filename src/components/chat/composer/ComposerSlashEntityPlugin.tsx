import { useEffect } from "react";
import { useLexicalComposerContext } from "@lexical/react/LexicalComposerContext";
import { $createTextNode, TextNode } from "lexical";
import {
  resolveSlashCommand,
  slashTokenSpans,
  type SlashCommandDefinition,
} from "../../../lib/slashCommands";
import {
  $createSlashCommandNode,
  $isSlashCommandNode,
} from "./SlashCommandNode";

export interface ComposerSlashEntityPluginProps {
  commands: SlashCommandDefinition[];
}

/**
 * Lexical plugin that automatically converts recognized slash command tokens into
 * `SlashCommandNode` entities, using `slashTokenSpans` and `resolveSlashCommand` as the
 * single source of truth. Unrecognized or uninstalled tokens are reverted to `TextNode`.
 */
export function ComposerSlashEntityPlugin({
  commands,
}: ComposerSlashEntityPluginProps) {
  const [editor] = useLexicalComposerContext();

  useEffect(() => {
    return editor.registerNodeTransform(TextNode, (node: TextNode) => {
      // Avoid re-processing nodes that are already SlashCommandNodes unless their command no longer resolves
      if ($isSlashCommandNode(node)) {
        const resolved = resolveSlashCommand(node.__commandName, commands);
        if (!resolved) {
          // Revert to plain text node
          const textNode = $createTextNode(node.getTextContent());
          node.replace(textNode);
        }
        return;
      }

      // Do not process non-entity text inside an existing SlashCommandNode
      if (node.getParent()?.getType() === "slash-command") {
        return;
      }

      const text = node.getTextContent();
      if (!text.includes("/")) {
        return;
      }

      const spans = slashTokenSpans(text);
      if (spans.length === 0) {
        return;
      }

      // Check if any span resolves to a command
      let targetSpan: (typeof spans)[0] | null = null;
      let targetCommand: SlashCommandDefinition | null = null;

      for (const span of spans) {
        const resolved = resolveSlashCommand(span.name, commands);
        if (resolved) {
          targetSpan = span;
          targetCommand = resolved;
          break;
        }
      }

      if (!targetSpan || !targetCommand) {
        return;
      }

      // Split text node around the resolved span
      const spanStart = targetSpan.start;
      const spanEnd = targetSpan.end;

      let splitNode = node;
      if (spanStart > 0) {
        const [, right] = splitNode.splitText(spanStart);
        splitNode = right;
      }

      if (spanEnd - spanStart < splitNode.getTextContent().length) {
        splitNode.splitText(spanEnd - spanStart);
      }

      const slashNode = $createSlashCommandNode(
        targetCommand.name,
        text.slice(spanStart, spanEnd),
      );

      splitNode.replace(slashNode);
    });
  }, [editor, commands]);

  return null;
}
