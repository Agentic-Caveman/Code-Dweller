import { TextNode, type EditorConfig, type NodeKey, type SerializedTextNode, type Spread } from "lexical";

type SerializedAgentMention = Spread<{ sessionId: string }, SerializedTextNode>;

/** A mention is literal text in drafts/transcripts and one editing unit. */
export class AgentMentionNode extends TextNode {
  __sessionId: string;

  static override getType(): string { return "agent-mention"; }
  static override clone(node: AgentMentionNode): AgentMentionNode {
    return new AgentMentionNode(node.__sessionId, node.__text, node.__key);
  }
  constructor(sessionId: string, text: string, key?: NodeKey) {
    super(text, key);
    this.__sessionId = sessionId;
    this.__mode = 1;
  }
  override isTextEntity(): true { return true; }
  override createDOM(config: EditorConfig): HTMLElement {
    const dom = super.createDOM(config);
    dom.className = "rounded-[6px] bg-[rgba(var(--mode-accent-rgb),0.16)] text-[var(--mode-accent)]";
    dom.setAttribute("data-agent-mention", this.__sessionId);
    return dom;
  }
  override exportJSON(): SerializedAgentMention {
    return { ...super.exportJSON(), type: "agent-mention", version: 1, sessionId: this.__sessionId };
  }
  static override importJSON(value: SerializedAgentMention): AgentMentionNode {
    return new AgentMentionNode(value.sessionId, value.text).updateFromJSON(value);
  }
}
