import { useEffect } from "react";
import { useLexicalComposerContext } from "@lexical/react/LexicalComposerContext";
import { $createTextNode, TextNode, type LexicalEditor } from "lexical";
import { agentMentionSpans, type MentionAgent } from "../../../lib/agentMentions";
import { AgentMentionNode } from "./AgentMentionNode";
import {
  resolveSlashCommand,
  slashTokenSpans,
  type SlashCommandDefinition,
} from "../../../lib/slashCommands";
import {
  $createSlashCommandNode,
  $isSlashCommandNode,
} from "./SlashCommandNode";
import { ExtensionInvocationNode } from "./ExtensionInvocationNode";
import type { ExtensionEntry } from "../../../ipc/extensions";
import { displayExtensionName, qualifiedExtensionName } from "../../../lib/slashCommands";

export interface ComposerSlashEntityPluginProps {
  commands: SlashCommandDefinition[];
  extensionEntries: ExtensionEntry[];
  agents?: MentionAgent[];
}

export function registerExtensionInvocations(editor: LexicalEditor, entries: ExtensionEntry[]) {
  return editor.registerNodeTransform(TextNode, (node) => {
    if (node instanceof ExtensionInvocationNode || node.isTextEntity()) return;
    const text = node.getTextContent();
    const pattern = /(^|\s)(\$[^\s$]+)(?=$|\s|[.,!?;:)}\]])/g;
    let match: RegExpExecArray | null;
    while ((match = pattern.exec(text)) !== null) {
      const name = match[2].slice(1).toLowerCase();
      const entry = entries.find((candidate) =>
        candidate.kind === "skill" && candidate.enabled && candidate.valid &&
        (qualifiedExtensionName(candidate).toLowerCase() === name || candidate.id.toLowerCase() === name ||
          displayExtensionName(candidate, entries).toLowerCase() === name),
      );
      if (!entry) continue;
      const start = match.index + match[1].length;
      const end = start + match[2].length;
      let part = node;
      if (start > 0) [, part] = part.splitText(start);
      if (end - start < part.getTextContentSize()) part.splitText(end - start);
      part.replace(new ExtensionInvocationNode({
        id: entry.id,
        kind: "skill",
        namespace: entry.namespace,
        name: qualifiedExtensionName(entry),
        tokenText: match[2],
        digest: entry.digest,
        registryRevision: entry.registryRevision,
        invocationId: crypto.randomUUID(),
      }, match[2]));
      return;
    }
  });
}

export function registerAgentMentions(editor: LexicalEditor, agents: MentionAgent[]) {
  return editor.registerNodeTransform(TextNode, (node) => {
    const following = node.getNextSibling()?.getTextContent() ?? "";
    if (node instanceof AgentMentionNode) {
      const match = agentMentionSpans(node.getTextContent() + (following || " "), agents)[0];
      if (!match || match.agent.sessionId !== node.__sessionId) node.replace($createTextNode(node.getTextContent()));
      return;
    }
    if (node.isTextEntity()) return;
    const previous = node.getPreviousSibling();
    if (previous instanceof AgentMentionNode && node.getTextContent() && !/^[\s.,!?;:)\]}]/.test(node.getTextContent())) {
      previous.replace($createTextNode(previous.getTextContent()));
    }
    const span = agentMentionSpans(node.getTextContent() + following, agents)[0];
    if (!span || span.end > node.getTextContentSize()) return;
    let part = node;
    if (span.start > 0) [, part] = part.splitText(span.start);
    if (part.getTextContentSize() > span.end - span.start) part.splitText(span.end - span.start);
    part.replace(new AgentMentionNode(span.agent.sessionId, part.getTextContent()));
  });
}

/**
 * Lexical plugin that automatically converts recognized slash command tokens into
 * `SlashCommandNode` entities, using `slashTokenSpans` and `resolveSlashCommand` as the
 * single source of truth. Unrecognized or uninstalled tokens are reverted to `TextNode`.
 */
export function ComposerSlashEntityPlugin({
  commands,
  extensionEntries,
  agents,
}: ComposerSlashEntityPluginProps) {
  const [editor] = useLexicalComposerContext();

  useEffect(() => registerAgentMentions(editor, agents ?? []), [editor, agents]);
  useEffect(() => registerExtensionInvocations(editor, extensionEntries), [editor, extensionEntries]);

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
      if (node.isTextEntity()) return;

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
