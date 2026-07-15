import { DEFAULT_STYLE, handlesFor, isLinear, markBounds, styleOf, type FontSize, type Mark, type Point } from "../../lib/paintingGeometry";
import type { PaintingObject } from "../../lib/paintingModel";
import {
  INK,
  linearLabelGap,
  linearLabelGapLookup,
  renderMark,
  type ResolveImageAsset,
} from "./markRendering";
import type { MarqueeState } from "./usePaintingCanvas";
import { unionBounds } from "./usePaintingCanvas";

/** Live label edit in progress — drives the stroke gap while the user types. */
export interface EditingLabelState {
  containerId?: string;
  existingId?: string;
  value: string;
  fontSize: FontSize;
}

const HANDLE_ACCENT = "rgba(var(--mode-accent-rgb),0.95)";
const BIND_ACCENT = "rgba(var(--mode-accent-rgb),0.55)";
const MARQUEE_FILL = "rgba(var(--mode-accent-rgb),0.08)";
const MARQUEE_STROKE = "rgba(var(--mode-accent-rgb),0.75)";

function normalizedMarquee(marquee: MarqueeState) {
  return {
    x: Math.min(marquee.origin.x, marquee.current.x),
    y: Math.min(marquee.origin.y, marquee.current.y),
    width: Math.abs(marquee.current.x - marquee.origin.x),
    height: Math.abs(marquee.current.y - marquee.origin.y),
  };
}

/**
 * Renders marks, the in-progress draft, the bind candidate highlight, a
 * zoom-compensated marquee, and selection chrome:
 *  - single selection → detailed bounding box + handles
 *  - multi selection → union bounds outline only (no group handles)
 * Labels (A1/S2/…) are internal manifest ids: debug overlay only, default
 * off, and never part of the artwork.
 * Handle sizes are divided by `zoom` so they stay a constant on-screen size.
 * Image marks resolve via `resolveImageAsset` (sync cache from the host surface).
 */
export function PaintingLayer({
  objects,
  draft,
  selectedIds,
  selectedId,
  selectedMark,
  marquee = null,
  bindCandidateId = null,
  zoom = 1,
  showLabels = false,
  editingLabel = null,
  lookup,
  resolveImageAsset,
}: {
  objects: PaintingObject[];
  draft: Mark | null;
  /** Authoritative multi-selection (preferred). */
  selectedIds?: string[];
  /** @deprecated singular — used only when selectedIds is omitted. */
  selectedId?: string | null;
  selectedMark?: Mark | null;
  marquee?: MarqueeState | null;
  bindCandidateId?: string | null;
  zoom?: number;
  showLabels?: boolean;
  editingLabel?: EditingLabelState | null;
  lookup?: (id: string) => Mark | undefined;
  /** Sync map/cache of imported image assets for live SVG image marks. */
  resolveImageAsset?: ResolveImageAsset;
}) {
  const ids =
    selectedIds ??
    (selectedId ? [selectedId] : []);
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

  const singleMark =
    ids.length === 1
      ? selectedMark ?? objects.find((object) => object.id === ids[0])?.mark ?? null
      : null;
  const multiMarks =
    ids.length > 1
      ? objects.filter((object) => ids.includes(object.id)).map((object) => object.mark)
      : [];
  const multiBox = multiMarks.length > 0 ? unionBounds(multiMarks) : null;

  return (
    <>
      {objects.map((object) =>
        // The label being edited lives in the textarea; hide the stale text
        // mark underneath so it doesn't double up.
        object.id === editingLabel?.existingId
          ? null
          : renderMark(object.mark, object.id, false, lookup, labelGapFor(object.mark), resolveImageAsset),
      )}
      {draft && renderMark(draft, "draft", true, lookup, undefined, resolveImageAsset)}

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

      {marquee &&
        (() => {
          const box = normalizedMarquee(marquee);
          return (
            <rect
              key="marquee"
              x={box.x}
              y={box.y}
              width={box.width}
              height={box.height}
              fill={MARQUEE_FILL}
              stroke={MARQUEE_STROKE}
              strokeWidth={strokeW}
              strokeDasharray={`${4 / zoom} ${3 / zoom}`}
              pointerEvents="none"
            />
          );
        })()}

      {singleMark &&
        ids.length === 1 &&
        (() => {
          const box = markBounds(singleMark);
          const handles = handlesFor(singleMark, { zoom });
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
                      fill="rgba(22,22,25,0.9)"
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
                      fill="rgba(22,22,25,0.95)"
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
                    fill="rgba(22,22,25,0.95)"
                    stroke={HANDLE_ACCENT}
                    strokeWidth={strokeW * 1.4}
                  />
                );
              })}
            </g>
          );
        })()}

      {multiBox &&
        ids.length > 1 &&
        (() => {
          // Union outline only — no group resize handles.
          return (
            <g key="multi-selection" pointerEvents="none">
              <rect
                x={multiBox.x - 4 / zoom}
                y={multiBox.y - 4 / zoom}
                width={multiBox.width + 8 / zoom}
                height={multiBox.height + 8 / zoom}
                fill="none"
                stroke={HANDLE_ACCENT}
                strokeWidth={strokeW}
                strokeDasharray={`${4 / zoom} ${3 / zoom}`}
              />
            </g>
          );
        })()}
    </>
  );
}

// Re-export Point for consumers that type marquee corners from this module.
export type { Point };
