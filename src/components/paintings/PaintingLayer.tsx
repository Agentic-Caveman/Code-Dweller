import { DEFAULT_STYLE, handlesFor, isLinear, markBounds, styleOf, type FontSize, type Mark } from "../../lib/paintingGeometry";
import type { PaintingObject } from "../../lib/paintingModel";
import { INK, linearLabelGap, linearLabelGapLookup, renderMark } from "./markRendering";

/** Live label edit in progress — drives the stroke gap while the user types. */
export interface EditingLabelState {
  containerId?: string;
  existingId?: string;
  value: string;
  fontSize: FontSize;
}

const HANDLE_ACCENT = "rgba(77,184,200,0.95)";
const BIND_ACCENT = "rgba(77,184,200,0.55)";

/**
 * Renders marks, the in-progress draft, the bind candidate highlight, and —
 * when a mark is selected — a clean bounding box plus its handles. Linear
 * marks show every real point directly on selection (plus the create-bend
 * midpoint on straight arrows); there is no hidden point-edit mode and no
 * phantom segment midpoints.
 * Labels (A1/S2/…) are internal manifest ids: debug overlay only, default
 * off, and never part of the artwork.
 * Handle sizes are divided by `zoom` so they stay a constant on-screen size.
 */
export function PaintingLayer({
  objects,
  draft,
  selectedId,
  selectedMark,
  bindCandidateId = null,
  zoom = 1,
  showLabels = false,
  editingLabel = null,
  lookup,
}: {
  objects: PaintingObject[];
  draft: Mark | null;
  selectedId: string | null;
  selectedMark: Mark | null;
  bindCandidateId?: string | null;
  zoom?: number;
  showLabels?: boolean;
  editingLabel?: EditingLabelState | null;
  lookup?: (id: string) => Mark | undefined;
}) {
  const handleR = 4.5 / zoom;
  const midR = 3 / zoom;
  const strokeW = 1 / zoom;
  const bindCandidate = bindCandidateId ? objects.find((object) => object.id === bindCandidateId) : undefined;
  // Arrow labels carve a gap in their container's stroke (rebuilt per render;
  // marks are immutable so reference identity keys are stable). While a label
  // is being typed, the gap tracks the live editor value so the stroke opens
  // immediately and grows with the text — never a line through the editor.
  const committedGapFor = linearLabelGapLookup(
    objects.map((object) => object.mark),
    (id) => objects.find((object) => object.id === id)?.mark,
  );
  const editingContainer = editingLabel?.containerId
    ? objects.find((object) => object.id === editingLabel.containerId)?.mark
    : undefined;
  const editingGap =
    editingContainer && isLinear(editingContainer)
      ? linearLabelGap(editingContainer, {
          kind: "text",
          x: 0,
          y: 0,
          text: editingLabel!.value || " ",
          style: { ...DEFAULT_STYLE, fontSize: editingLabel!.fontSize },
        })
      : undefined;
  const labelGapFor = (mark: Mark) => (editingGap && mark === editingContainer ? editingGap : committedGapFor(mark));

  return (
    <>
      {objects.map((object) =>
        // The label being edited lives in the textarea; hide the stale text
        // mark underneath so it doesn't double up.
        object.id === editingLabel?.existingId ? null : renderMark(object.mark, object.id, false, lookup, labelGapFor(object.mark)),
      )}
      {draft && renderMark(draft, "draft", true, lookup)}

      {bindCandidate &&
        (() => {
          const box = markBounds(bindCandidate.mark);
          return (
            <rect
              key="bind-candidate"
              x={box.x - 3 / zoom}
              y={box.y - 3 / zoom}
              width={box.width + 6 / zoom}
              height={box.height + 6 / zoom}
              rx={6 / zoom}
              fill="none"
              stroke={BIND_ACCENT}
              strokeWidth={2 / zoom}
              pointerEvents="none"
            />
          );
        })()}

      {showLabels &&
        objects.map((object) => {
          if (object.mark.kind === "redact") return null;
          const box = markBounds(object.mark);
          return (
            <text
              key={`label-${object.id}`}
              x={box.x}
              y={Math.max(11 / zoom, box.y - 6 / zoom)}
              fill={object.mark.kind === "text" ? INK : styleOf(object.mark).strokeColor}
              fontSize={10 / zoom}
              fontFamily="monospace"
              opacity={0.8}
            >
              {object.label}
            </text>
          );
        })}

      {selectedMark &&
        selectedId &&
        (() => {
          const box = markBounds(selectedMark);
          const handles = handlesFor(selectedMark, { zoom });
          return (
            <g key="selection" pointerEvents="none">
              <rect
                x={box.x - 4 / zoom}
                y={box.y - 4 / zoom}
                width={box.width + 8 / zoom}
                height={box.height + 8 / zoom}
                fill="none"
                stroke={HANDLE_ACCENT}
                strokeWidth={strokeW}
                strokeDasharray={`${4 / zoom} ${3 / zoom}`}
              />
              {handles.map((handle, index) => {
                if (handle.type === "midpoint") {
                  return (
                    <circle
                      key={`h-${index}`}
                      cx={handle.at.x}
                      cy={handle.at.y}
                      r={midR}
                      fill="rgba(13,27,46,0.9)"
                      stroke={HANDLE_ACCENT}
                      strokeWidth={strokeW}
                      opacity={0.55}
                    />
                  );
                }
                if (handle.type === "point") {
                  return (
                    <circle
                      key={`h-${index}`}
                      cx={handle.at.x}
                      cy={handle.at.y}
                      r={handleR}
                      fill="rgba(13,27,46,0.95)"
                      stroke={HANDLE_ACCENT}
                      strokeWidth={strokeW * 1.4}
                    />
                  );
                }
                return (
                  <rect
                    key={`h-${index}`}
                    x={handle.at.x - handleR}
                    y={handle.at.y - handleR}
                    width={handleR * 2}
                    height={handleR * 2}
                    fill="rgba(13,27,46,0.95)"
                    stroke={HANDLE_ACCENT}
                    strokeWidth={strokeW * 1.4}
                  />
                );
              })}
            </g>
          );
        })()}
    </>
  );
}
