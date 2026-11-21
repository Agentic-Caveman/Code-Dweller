import {
  TextNode,
  type EditorConfig,
  type LexicalNode,
  type NodeKey,
  type SerializedTextNode,
  type Spread,
} from "lexical";
import type { StagedExtensionReference } from "../../../stores/extensionsStore";

type InvocationIdentity = Omit<StagedExtensionReference, "start" | "end">;

export type SerializedExtensionInvocationNode = Spread<
  InvocationIdentity,
  SerializedTextNode
>;

/** A stable registry identity displayed as one editable composer token. */
export class ExtensionInvocationNode extends TextNode {
  __identity: InvocationIdentity;

  static override getType(): string {
    return "extension-invocation";
  }

  static override clone(node: ExtensionInvocationNode): ExtensionInvocationNode {
    return new ExtensionInvocationNode(node.__identity, node.__text, node.__key);
  }

  constructor(identity: InvocationIdentity, text = identity.tokenText, key?: NodeKey) {
    super(text, key);
    this.__identity = identity;
    this.__mode = 1;
  }

  override isTextEntity(): true {
    return true;
  }

  override createDOM(config: EditorConfig): HTMLElement {
    const dom = super.createDOM(config);
    dom.className = this.__identity.kind === "skill"
      ? "rounded-[6px] bg-[rgba(var(--mode-accent-rgb),0.16)] text-[var(--mode-accent)]"
      : "rounded-[6px] bg-[rgba(201,168,76,0.16)] text-[var(--accent-gold)]";
    dom.setAttribute("data-extension-invocation", this.__identity.id);
    dom.setAttribute("data-extension-kind", this.__identity.kind);
    return dom;
  }

  override updateDOM(
    previous: ExtensionInvocationNode,
    dom: HTMLElement,
    config: EditorConfig,
  ): boolean {
    const updated = super.updateDOM(previous as this, dom, config);
    if (previous.__identity.id !== this.__identity.id) {
      dom.setAttribute("data-extension-invocation", this.__identity.id);
    }
    if (previous.__identity.kind !== this.__identity.kind) {
      dom.setAttribute("data-extension-kind", this.__identity.kind);
    }
    return updated;
  }

  referenceAt(start: number): StagedExtensionReference {
    return {
      ...this.__identity,
      start,
      end: start + this.getTextContent().length,
    };
  }

  override exportJSON(): SerializedExtensionInvocationNode {
    return {
      ...super.exportJSON(),
      ...this.__identity,
      type: "extension-invocation",
      version: 1,
    };
  }

  static override importJSON(
    value: SerializedExtensionInvocationNode,
  ): ExtensionInvocationNode {
    const node = new ExtensionInvocationNode({
      id: value.id,
      kind: value.kind,
      namespace: value.namespace,
      name: value.name,
      tokenText: value.tokenText,
      digest: value.digest,
      registryRevision: value.registryRevision,
      invocationId: value.invocationId,
    }, value.text);
    node.setFormat(value.format);
    node.setDetail(value.detail);
    node.setMode(value.mode);
    node.setStyle(value.style);
    return node;
  }
}

export function $isExtensionInvocationNode(
  node: LexicalNode | null | undefined,
): node is ExtensionInvocationNode {
  return node instanceof ExtensionInvocationNode;
}
