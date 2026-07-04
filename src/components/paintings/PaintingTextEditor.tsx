import { useEffect, useRef } from "react";
import { lineHeightFor } from "../../lib/paintingGeometry";
import { HAND_FONT_FAMILY } from "./markRendering";
import type { EditingText } from "./usePaintingCanvas";

/**
 * In-place text editor for Cave Paintings. Lifecycle rules (Excalidraw's):
 * it is created on pointerup — never pointerdown — and focused a frame
 * later, so the opening interaction cannot blur it out of existence. Enter
 * is a newline; Escape and Ctrl+Enter commit; blur commits; empty commit
 * deletes. Escape never discards typed work.
 */
export function PaintingTextEditor({
  editing,
  fontSize,
  color,
  onChange,
  onCommit,
}: {
  editing: EditingText;
  fontSize: number;
  color: string;
  onChange: (value: string) => void;
  onCommit: () => void;
}) {
  // Container labels (shape/arrow text) render centered on their anchor, so
  // the editor centers itself too — the caret sits exactly where the text
  // will land, matching Excalidraw's in-place label editing.
  const centered = Boolean(editing.containerId);
  const ref = useRef<HTMLTextAreaElement | null>(null);

  useEffect(() => {
    const frame = requestAnimationFrame(() => {
      const node = ref.current;
      if (!node) return;
      node.focus();
      node.setSelectionRange(node.value.length, node.value.length);
    });
    return () => cancelAnimationFrame(frame);
  }, []);

  const lines = editing.value.split("\n");
  const widestLine = Math.max(8, ...lines.map((line) => line.length));

  return (
    <textarea
      ref={ref}
      value={editing.value}
      rows={lines.length}
      onChange={(event) => onChange(event.target.value)}
      onKeyDown={(event) => {
        event.stopPropagation();
        if (event.key === "Escape" || (event.key === "Enter" && event.ctrlKey)) {
          event.preventDefault();
          onCommit();
        }
      }}
      onPointerDown={(event) => event.stopPropagation()}
      onBlur={onCommit}
      className="absolute z-10 resize-none overflow-hidden border-none bg-transparent outline-none"
      style={{
        left: editing.x,
        top: editing.y,
        color,
        fontFamily: HAND_FONT_FAMILY,
        fontSize,
        lineHeight: `${lineHeightFor(fontSize)}px`,
        width: `${widestLine + 2}ch`,
        minWidth: centered ? undefined : 140,
        whiteSpace: "pre",
        caretColor: color,
        transform: centered ? "translateX(-50%)" : undefined,
        textAlign: centered ? "center" : undefined,
      }}
      placeholder={centered ? "" : "type… (Esc or Ctrl+Enter to place)"}
      spellCheck={false}
    />
  );
}
