import {
  $getSelection,
  $isRangeSelection,
  $isTextNode,
  $isElementNode,
  $isLineBreakNode,
  $getRoot,
  type RootNode,
  type LexicalNode,
} from "lexical";

export interface SelectionInfo {
  caret: number;
  collapsed: boolean;
}

/**
 * Calculates absolute plain-text character offset for current Lexical selection.
 */
export function getPlainTextSelectionInfo(): SelectionInfo | null {
  const selection = $getSelection();
  if (!$isRangeSelection(selection)) {
    return null;
  }

  const root = $getRoot();
  const anchorNode = selection.anchor.getNode();
  const anchorOffset = selection.anchor.offset;

  let currentOffset = 0;
  let caret = 0;
  let found = false;

  function traverse(node: LexicalNode) {
    if (found) return;

    if (node.getKey() === anchorNode.getKey()) {
      if ($isTextNode(node)) {
        caret = currentOffset + Math.min(anchorOffset, node.getTextContent().length);
      } else {
        // Anchor is element node (e.g. paragraph or root); offset is child index
        let childOffset = 0;
        if ($isElementNode(node)) {
          const children = node.getChildren();
          for (let i = 0; i < Math.min(anchorOffset, children.length); i++) {
            childOffset += getPlainNodeLength(children[i]);
          }
        }
        caret = currentOffset + childOffset;
      }
      found = true;
      return;
    }

    if ($isTextNode(node)) {
      currentOffset += node.getTextContent().length;
    } else if ($isLineBreakNode(node)) {
      currentOffset += 1; // '\n'
    } else if ($isElementNode(node)) {
      for (const child of node.getChildren()) {
        traverse(child);
        if (found) return;
      }
    }
  }

  traverse(root);

  if (!found) {
    // Fallback if anchor wasn't found in traversal
    caret = currentOffset;
  }

  return {
    caret,
    collapsed: selection.isCollapsed(),
  };
}

function getPlainNodeLength(node: LexicalNode): number {
  if ($isTextNode(node)) {
    return node.getTextContent().length;
  }
  if ($isLineBreakNode(node)) {
    return 1;
  }
  if ($isElementNode(node)) {
    let len = 0;
    for (const child of node.getChildren()) {
      len += getPlainNodeLength(child);
    }
    return len;
  }
  return 0;
}

/**
 * Positions caret at target absolute plain-text offset within the root node.
 */
export function setPlainTextCaret(root: RootNode, targetOffset: number): void {
  const safeTarget = Math.max(0, targetOffset);
  let currentOffset = 0;
  let placed = false;

  function traverse(node: LexicalNode) {
    if (placed) return;

    if ($isTextNode(node)) {
      const textLen = node.getTextContent().length;
      if (currentOffset + textLen >= safeTarget) {
        const localOffset = Math.min(textLen, Math.max(0, safeTarget - currentOffset));
        node.select(localOffset, localOffset);
        placed = true;
        return;
      }
      currentOffset += textLen;
    } else if ($isLineBreakNode(node)) {
      if (currentOffset + 1 >= safeTarget) {
        node.selectNext(0, 0);
        placed = true;
        return;
      }
      currentOffset += 1;
    } else if ($isElementNode(node)) {
      const children = node.getChildren();
      for (const child of children) {
        traverse(child);
        if (placed) return;
      }
    }
  }

  traverse(root);

  if (!placed) {
    // Select end of root if offset is beyond content length
    root.selectEnd();
  }
}
