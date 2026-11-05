import {
  TextNode,
  type EditorConfig,
  type LexicalNode,
  type NodeKey,
  type SerializedTextNode,
  type Spread,
} from "lexical";

export type SerializedSlashCommandNode = Spread<
  {
    commandName: string;
  },
  SerializedTextNode
>;

/**
 * Lexical text entity node representing a recognized slash command token in the composer.
 *
 * `isTextEntity(): true` forces Lexical to treat the slash command as an atomic editing unit,
 * while `getTextContent()` preserves literal text serialization (e.g. "/some-skill").
 */
export class SlashCommandNode extends TextNode {
  __commandName: string;

  static override getType(): string {
    return "slash-command";
  }

  static override clone(node: SlashCommandNode): SlashCommandNode {
    return new SlashCommandNode(node.__commandName, node.__text, node.__key);
  }

  constructor(commandName: string, text?: string, key?: NodeKey) {
    super(text ?? `/${commandName}`, key);
    this.__commandName = commandName;
    // Set internal mode property directly (1 = "token") during construction.
    // Calling setMode("token") during clone construction invokes getWritable() on a keyed node,
    // which recursively re-invokes clone and causes a RangeError stack overflow.
    this.__mode = 1;
  }

  override createDOM(config: EditorConfig): HTMLElement {
    const dom = super.createDOM(config);
    dom.className = "rounded-[6px] bg-[rgba(var(--mode-accent-rgb),0.16)] text-[var(--mode-accent)]";
    dom.setAttribute("data-slash-command-node", this.__commandName);
    return dom;
  }

  override updateDOM(
    prevNode: SlashCommandNode,
    dom: HTMLElement,
    config: EditorConfig,
  ): boolean {
    const updated = super.updateDOM(prevNode as this, dom, config);
    if (prevNode.__commandName !== this.__commandName) {
      dom.setAttribute("data-slash-command-node", this.__commandName);
    }
    return updated;
  }

  override isTextEntity(): true {
    return true;
  }

  override exportJSON(): SerializedSlashCommandNode {
    return {
      ...super.exportJSON(),
      commandName: this.__commandName,
      type: "slash-command",
      version: 1,
    };
  }

  static override importJSON(
    serializedNode: SerializedSlashCommandNode,
  ): SlashCommandNode {
    const node = $createSlashCommandNode(
      serializedNode.commandName,
      serializedNode.text,
    );
    node.setFormat(serializedNode.format);
    node.setDetail(serializedNode.detail);
    node.setMode(serializedNode.mode);
    node.setStyle(serializedNode.style);
    return node;
  }
}

export function $createSlashCommandNode(
  commandName: string,
  text?: string,
): SlashCommandNode {
  return new SlashCommandNode(commandName, text);
}

export function $isSlashCommandNode(
  node: LexicalNode | null | undefined,
): node is SlashCommandNode {
  return node instanceof SlashCommandNode;
}
