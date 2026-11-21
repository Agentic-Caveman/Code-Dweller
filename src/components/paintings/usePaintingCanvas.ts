import { useCallback, useMemo, useRef, useState } from "react";
import {
  DEFAULT_STYLE,
  findBindTarget,
  handleTolerance,
  handlesFor,
  hitHandle,
  hitTestMarks,
  insideShape,
  isLinear,
  isShape,
  makeBinding,
  markBounds,
  lineHeightFor,
  markHit,
  newSeed,
  polylineMidpoint,
  resizedShape,
  syncBindings,
  translated,
  withBoundEndpoints,
  withInsertedPoint,
  withMovedPoint,
  type Handle,
  type Mark,
  type MarkStyle,
  type Point,
  type Rect,
} from "../../lib/paintingGeometry";
import { assignLabel, type LabelCounters, type PaintingObject } from "../../lib/paintingModel";

export type PaintingTool =
  | "select"
  | "pen"
  | "rect"
  | "ellipse"
  | "diamond"
  | "arrow"
  | "line"
  | "text"
  | "redact";

export interface PointerModifiers {
  ctrlKey: boolean;
  altKey: boolean;
}

export interface EditingText {
  x: number;
  y: number;
  value: string;
  containerId?: string;
  existingId?: string;
}

/** Live marquee in frame coordinates (origin + current corner). */
export interface MarqueeState {
  origin: Point;
  current: Point;
}

type LinearMark = Extract<Mark, { kind: "arrow" | "line" }>;

type Interaction =
  | { type: "draft"; mark: Mark; origin: Point; moved: boolean }
  | { type: "marquee"; origin: Point; current: Point }
  | { type: "move"; objectIds: string[]; last: Point; moved: boolean }
  | { type: "handle"; objectId: string; handle: Handle }
  | null;

function makeObjectId(existingCount: number): string {
  return `obj-${Date.now().toString(36)}-${existingCount}-${Math.floor(Math.random() * 1e4)}`;
}

function normalizedRect(a: Point, b: Point): Rect {
  return { x: Math.min(a.x, b.x), y: Math.min(a.y, b.y), width: Math.abs(a.x - b.x), height: Math.abs(a.y - b.y) };
}

/** Axis-aligned rect intersection (positive area or edge touch counts). */
export function rectsIntersect(a: Rect, b: Rect): boolean {
  return a.x <= b.x + b.width && a.x + a.width >= b.x && a.y <= b.y + b.height && a.y + a.height >= b.y;
}

/** Marks whose real markBounds intersect the marquee (all kinds, including images). */
export function idsInMarquee(objects: PaintingObject[], marquee: Rect): string[] {
  return objects.filter((object) => rectsIntersect(markBounds(object.mark), marquee)).map((object) => object.id);
}

export function unionBounds(marks: Mark[]): Rect | null {
  if (marks.length === 0) return null;
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const mark of marks) {
    const box = markBounds(mark);
    minX = Math.min(minX, box.x);
    minY = Math.min(minY, box.y);
    maxX = Math.max(maxX, box.x + box.width);
    maxY = Math.max(maxY, box.y + box.height);
  }
  return { x: minX, y: minY, width: maxX - minX, height: maxY - minY };
}

/**
 * Shared drawing engine for the Paint the Cave overlay and the Cave Wall
 * editor. Callers pass frame-space points (already un-transformed from screen
 * or camera space) plus pointer modifiers; the engine owns objects, drafts,
 * multi-point drawing, multi-selection (selectedIds), marquee selection, group
 * move/delete/style, point editing, bindings, and undo/redo.
 *
 * Contract: stored geometry is the only geometry. Bindings are applied by
 * mutating connector points at write time (`syncBindings`) — never resolved
 * at render time — so what the user grabs is always what they see.
 */
export function usePaintingCanvas(initial: {
  objects?: PaintingObject[];
  counters?: LabelCounters;
  onDirty?: () => void;
  zoom?: number;
  /** Starting tool (default "pen"). Callers change tools via setTool after mount. */
  initialTool?: PaintingTool;
}) {
  const [objects, setObjectsState] = useState<PaintingObject[]>(initial.objects ?? []);
  const [counters, setCounters] = useState<LabelCounters>(initial.counters ?? {});
  const [tool, setToolState] = useState<PaintingTool>(initial.initialTool ?? "pen");
  const [toolLocked, setToolLocked] = useState(false);
  const [style, setStyleState] = useState<MarkStyle>(DEFAULT_STYLE);
  /** Authoritative selection: zero or more object ids. */
  const [selectedIds, setSelectedIds] = useState<string[]>([]);
  const [draft, setDraft] = useState<Mark | null>(null);
  const [multi, setMulti] = useState<LinearMark | null>(null);
  const [editingText, setEditingText] = useState<EditingText | null>(null);
  const [bindCandidateId, setBindCandidateId] = useState<string | null>(null);
  const [marquee, setMarquee] = useState<MarqueeState | null>(null);

  const interaction = useRef<Interaction>(null);
  const pendingText = useRef<Point | null>(null);
  const undoStack = useRef<PaintingObject[][]>([]);
  const redoStack = useRef<PaintingObject[][]>([]);
  const onDirty = initial.onDirty;
  const zoom = initial.zoom ?? 1;

  const clearSelection = useCallback(() => {
    setSelectedIds([]);
  }, []);

  const setSelection = useCallback((ids: string[]) => {
    setSelectedIds(ids);
  }, []);

  /** Compatibility: singular setter replaces selection with one id or clears. */
  const setSelectedId = useCallback((id: string | null) => {
    setSelectedIds(id ? [id] : []);
  }, []);

  const lookup = useCallback(
    (id: string): Mark | undefined => objects.find((object) => object.id === id)?.mark,
    [objects],
  );

  const commit = useCallback(
    (next: PaintingObject[]) => {
      undoStack.current.push(objects);
      redoStack.current = [];
      setObjectsState(syncBindings(next));
      onDirty?.();
    },
    [objects, onDirty],
  );

  // Used during a drag: no history push per pointermove (history was pushed
  // at gesture start).
  const replaceLive = useCallback((next: PaintingObject[]) => {
    setObjectsState(syncBindings(next));
  }, []);

  const addMark = useCallback(
    (mark: Mark): string => {
      const { label, counters: nextCounters } = assignLabel(counters, mark.kind);
      const id = makeObjectId(objects.length);
      setCounters(nextCounters);
      commit([...objects, { id, label, mark, createdAt: new Date().toISOString() }]);
      return id;
    },
    [counters, objects, commit],
  );

  /**
   * Public undoable image insertion. Callers persist raster bytes via
   * painting_save_asset first, then pass a durable image mark (assetId only).
   * Selects the new mark immediately and marks the canvas dirty via commit.
   */
  const insertImageMark = useCallback(
    (mark: Extract<Mark, { kind: "image" }>): string => {
      if (mark.kind !== "image") {
        throw new Error('insertImageMark requires kind "image"');
      }
      const id = addMark(mark);
      setSelectedIds([id]);
      setToolState("select");
      setDraft(null);
      setMulti(null);
      setMarquee(null);
      interaction.current = null;
      return id;
    },
    [addMark],
  );

  const undo = useCallback(() => {
    const previous = undoStack.current.pop();
    if (!previous) return;
    redoStack.current.push(objects);
    setObjectsState(previous);
    setSelectedIds([]);
    setDraft(null);
    setMulti(null);
    setMarquee(null);
    interaction.current = null;
    onDirty?.();
  }, [objects, onDirty]);

  const redo = useCallback(() => {
    const next = redoStack.current.pop();
    if (!next) return;
    undoStack.current.push(objects);
    setObjectsState(next);
    setSelectedIds([]);
    setDraft(null);
    setMulti(null);
    setMarquee(null);
    interaction.current = null;
    onDirty?.();
  }, [objects, onDirty]);

  /** Delete every selected mark in one undo entry. */
  const deleteSelected = useCallback(() => {
    if (selectedIds.length === 0) return;
    const remove = new Set(selectedIds);
    commit(objects.filter((object) => !remove.has(object.id)));
    setSelectedIds([]);
  }, [selectedIds, objects, commit]);

  const setObjects = useCallback((next: PaintingObject[], nextCounters?: LabelCounters) => {
    undoStack.current = [];
    redoStack.current = [];
    setObjectsState(next);
    if (nextCounters) setCounters(nextCounters);
    setSelectedIds([]);
    setDraft(null);
    setMulti(null);
    setMarquee(null);
    setEditingText(null);
    setBindCandidateId(null);
  }, []);

  /**
   * Style changes apply to the next mark AND to every selected non-redaction,
   * non-image mark (images have no stroke style).
   */
  const setStyle = useCallback(
    (patch: Partial<MarkStyle>) => {
      setStyleState((current) => ({ ...current, ...patch }));
      if (selectedIds.length === 0) return;
      const selected = new Set(selectedIds);
      const anyStylable = objects.some(
        (object) => selected.has(object.id) && object.mark.kind !== "redact" && object.mark.kind !== "image",
      );
      if (!anyStylable) return;
      commit(
        objects.map((object) =>
          selected.has(object.id) && object.mark.kind !== "redact" && object.mark.kind !== "image"
            ? { ...object, mark: { ...object.mark, style: { ...object.mark.style, ...patch } } }
            : object,
        ),
      );
    },
    [selectedIds, objects, commit],
  );

  const commitEditingText = useCallback(() => {
    const current = editingText;
    if (!current) return;
    setEditingText(null);
    const text = current.value.replace(/\s+$/, "");
    if (current.existingId) {
      if (text.length === 0) {
        commit(objects.filter((object) => object.id !== current.existingId));
      } else {
        commit(
          objects.map((object) =>
            object.id === current.existingId && object.mark.kind === "text"
              ? { ...object, mark: { ...object.mark, text } }
              : object,
          ),
        );
      }
    } else if (text.length > 0) {
      addMark({ kind: "text", x: current.x, y: current.y, text, containerId: current.containerId, style });
    }
  }, [editingText, objects, commit, addMark, style]);

  const bindCandidateFor = useCallback(
    (point: Point, modifiers: PointerModifiers) => {
      if (modifiers.ctrlKey) return null;
      return findBindTarget(
        objects.map((object) => ({ id: object.id, mark: object.mark })),
        point,
        zoom,
      );
    },
    [objects, zoom],
  );

  /** Attach a binding to one end of a not-yet-committed linear mark. */
  const withEndBinding = useCallback(
    (mark: LinearMark, end: "start" | "end", point: Point, modifiers: PointerModifiers): LinearMark => {
      const target = bindCandidateFor(point, modifiers);
      if (!target) return mark;
      const binding = makeBinding(modifiers.altKey ? { ...target, mode: "inside" } : target, point);
      const bound: LinearMark = { ...mark, [end === "start" ? "startBinding" : "endBinding"]: binding };
      return withBoundEndpoints(bound, lookup);
    },
    [bindCandidateFor, lookup],
  );

  const finalizeMulti = useCallback(() => {
    setBindCandidateId(null);
    if (!multi) return;
    setMulti(null);
    // Drop the uncommitted preview, then collapse duplicates (a double-click
    // finalize commits the same point twice on its way in).
    const points = multi.points
      .slice(0, -1)
      .filter((point, index, all) => index === 0 || Math.hypot(point.x - all[index - 1].x, point.y - all[index - 1].y) >= 1);
    if (points.length < 2) return;
    let mark: LinearMark = { ...multi, points };
    mark = withEndBinding(mark, "start", points[0], { ctrlKey: false, altKey: false });
    mark = withEndBinding(mark, "end", points[points.length - 1], { ctrlKey: false, altKey: false });
    const id = addMark(mark);
    if (!toolLocked) {
      setToolState("select");
      setSelectedIds([id]);
    }
  }, [multi, withEndBinding, addMark, toolLocked]);

  /** Switching tools mid-polyline finalizes it — never strands or drops it. Clears selection. */
  const setTool = useCallback(
    (next: PaintingTool) => {
      if (multi) finalizeMulti();
      setToolState(next);
      setSelectedIds([]);
      setMarquee(null);
      interaction.current = null;
    },
    [multi, finalizeMulti],
  );

  const containerAt = useCallback(
    (point: Point) =>
      objects
        .slice()
        .reverse()
        .find((object) => isShape(object.mark) && insideShape(object.mark.kind, markBounds(object.mark), point)),
    [objects],
  );

  const handlePointerDown = useCallback(
    (point: Point, _modifiers: PointerModifiers) => {
      if (editingText) {
        commitEditingText();
        return;
      }

      // Multi-point drawing: each press commits the preview point and starts
      // the next one. Enter/Escape/double-click finalize.
      if (multi) {
        setMulti({ ...multi, points: [...multi.points.slice(0, -1), point, point] });
        return;
      }

      if (tool === "text") {
        // The editor opens on pointerup so the browser's mousedown focus
        // default can't blur it out of existence.
        pendingText.current = point;
        return;
      }

      if (tool === "select") {
        const tolerance = handleTolerance(zoom);

        // Handles only for a single selection (detailed handles, no multi group handles).
        if (selectedIds.length === 1) {
          const selected = objects.find((object) => object.id === selectedIds[0]);
          if (selected) {
            const handle = hitHandle(handlesFor(selected.mark, { zoom }), point, tolerance);
            if (handle && handle.type === "midpoint" && isLinear(selected.mark)) {
              undoStack.current.push(objects);
              redoStack.current = [];
              const inserted = withInsertedPoint(selected.mark, handle.afterIndex, handle.at);
              setObjectsState(objects.map((object) => (object.id === selected.id ? { ...object, mark: inserted } : object)));
              interaction.current = {
                type: "handle",
                objectId: selected.id,
                handle: { type: "point", index: handle.afterIndex + 1, at: handle.at },
              };
              onDirty?.();
              return;
            }
            if (handle) {
              undoStack.current.push(objects);
              redoStack.current = [];
              interaction.current = { type: "handle", objectId: selected.id, handle };
              return;
            }
          }
        }

        const hit = hitTestMarks(
          objects.map((object) => object.mark),
          point,
        );
        if (hit >= 0) {
          const hitId = objects[hit].id;
          // Dragging an object already in a multi-selection moves the full set.
          const movingIds = selectedIds.includes(hitId) && selectedIds.length > 1 ? selectedIds : [hitId];
          if (!(selectedIds.includes(hitId) && selectedIds.length > 1)) {
            setSelectedIds([hitId]);
          }
          undoStack.current.push(objects);
          redoStack.current = [];
          interaction.current = { type: "move", objectIds: movingIds, last: point, moved: false };
        } else {
          // Empty-canvas drag: marquee selection. Click (no move) clears selection on up.
          setSelectedIds([]);
          interaction.current = { type: "marquee", origin: point, current: point };
          setMarquee({ origin: point, current: point });
        }
        return;
      }

      // Drawing tools.
      let mark: Mark;
      if (tool === "pen") {
        mark = { kind: "pen", points: [point], seed: newSeed(), style };
      } else if (tool === "arrow" || tool === "line") {
        mark = { kind: tool, points: [point, point], seed: newSeed(), style };
      } else if (tool === "redact") {
        mark = { kind: "redact", x: point.x, y: point.y, width: 0, height: 0 };
      } else {
        mark = { kind: tool, x: point.x, y: point.y, width: 0, height: 0, seed: newSeed(), style };
      }
      interaction.current = { type: "draft", mark, origin: point, moved: false };
      setDraft(mark);
    },
    [editingText, multi, tool, objects, selectedIds, zoom, style, commitEditingText, onDirty],
  );

  const handlePointerMove = useCallback(
    (point: Point, modifiers: PointerModifiers) => {
      // Hover behaviors (no button held).
      if (multi) {
        setMulti((current) =>
          current ? { ...current, points: [...current.points.slice(0, -1), point] } : current,
        );
        setBindCandidateId(bindCandidateFor(point, modifiers)?.object.id ?? null);
        return;
      }

      const current = interaction.current;
      if (!current) return;

      if (current.type === "draft") {
        const mark = current.mark;
        let next: Mark;
        if (mark.kind === "pen") {
          next = { ...mark, points: [...mark.points, point] };
        } else if (isLinear(mark)) {
          next = { ...mark, points: [mark.points[0], point] };
          setBindCandidateId(bindCandidateFor(point, modifiers)?.object.id ?? null);
        } else {
          // The normalized x/y moves when dragging toward the top or left.
          // Keep the pointer-down corner fixed across every pointermove;
          // using mark.x/y would shrink the box instead of growing it.
          next = { ...mark, ...normalizedRect(current.origin, point) } as Mark;
        }
        interaction.current = { type: "draft", mark: next, origin: current.origin, moved: true };
        setDraft(next);
        return;
      }

      if (current.type === "marquee") {
        interaction.current = { type: "marquee", origin: current.origin, current: point };
        setMarquee({ origin: current.origin, current: point });
        return;
      }

      if (current.type === "move") {
        const dx = point.x - current.last.x;
        const dy = point.y - current.last.y;
        const ids = new Set(current.objectIds);
        interaction.current = { type: "move", objectIds: current.objectIds, last: point, moved: true };
        replaceLive(
          objects.map((object) =>
            ids.has(object.id) ? { ...object, mark: translated(object.mark, dx, dy) } : object,
          ),
        );
        return;
      }

      if (current.type === "handle") {
        if (current.handle.type === "point") {
          const target = objects.find((object) => object.id === current.objectId);
          if (target && isLinear(target.mark)) {
            const isEndpoint =
              current.handle.index === 0 || current.handle.index === target.mark.points.length - 1;
            if (isEndpoint) setBindCandidateId(bindCandidateFor(point, modifiers)?.object.id ?? null);
          }
        }
        replaceLive(
          objects.map((object) => {
            if (object.id !== current.objectId) return object;
            const mark = object.mark;
            if (current.handle.type === "resize" && (isShape(mark) || mark.kind === "redact" || mark.kind === "image")) {
              return { ...object, mark: resizedShape(mark, current.handle.corner, point) };
            }
            if (current.handle.type === "point" && isLinear(mark)) {
              return { ...object, mark: withMovedPoint(mark, current.handle.index, point) };
            }
            return object;
          }),
        );
        return;
      }
    },
    [multi, objects, bindCandidateFor, replaceLive],
  );

  const handlePointerUp = useCallback(
    (point: Point, modifiers: PointerModifiers) => {
      if (pendingText.current) {
        const at = pendingText.current;
        pendingText.current = null;
        // Text-tool click on existing text edits it instead of stacking a new note.
        const existing = objects
          .slice()
          .reverse()
          .find((object) => object.mark.kind === "text" && markHit(object.mark, at));
        if (existing && existing.mark.kind === "text") {
          setEditingText({
            x: existing.mark.x,
            y: existing.mark.y,
            value: existing.mark.text,
            existingId: existing.id,
            containerId: existing.mark.containerId,
          });
          return;
        }
        const container = containerAt(at);
        setEditingText({ x: at.x, y: at.y, value: "", containerId: container?.id });
        return;
      }

      const current = interaction.current;
      interaction.current = null;
      setBindCandidateId(null);
      if (!current) return;

      if (current.type === "marquee") {
        setMarquee(null);
        const box = normalizedRect(current.origin, current.current);
        const moved = box.width >= 3 || box.height >= 3;
        if (moved) {
          // Empty-canvas drag selects every mark whose real markBounds intersects the marquee.
          setSelectedIds(idsInMarquee(objects, box));
        } else {
          // Click empty canvas: clear selection (already cleared on down).
          setSelectedIds([]);
        }
        return;
      }

      if (current.type === "draft") {
        setDraft(null);
        const mark = current.mark;
        const box = markBounds(mark);
        const degenerate = box.width < 3 && box.height < 3 && !(mark.kind === "pen" && mark.points.length > 2);
        if (degenerate) {
          // A click with a linear tool starts multi-point drawing instead of
          // silently discarding the gesture.
          if (isLinear(mark)) setMulti({ ...mark, points: [mark.points[0], mark.points[0]] });
          return;
        }
        let finalMark = mark;
        if (isLinear(mark)) {
          finalMark = withEndBinding(mark, "start", mark.points[0], modifiers);
          finalMark = withEndBinding(finalMark as LinearMark, "end", point, modifiers);
        }
        const id = addMark(finalMark);
        if (mark.kind !== "pen" && !toolLocked) {
          setToolState("select");
          setSelectedIds([id]);
        }
        return;
      }

      if (current.type === "handle" && current.handle.type === "point") {
        const object = objects.find((o) => o.id === current.objectId);
        if (object && isLinear(object.mark)) {
          const isStart = current.handle.index === 0;
          const isEnd = current.handle.index === object.mark.points.length - 1;
          if (isStart || isEnd) {
            const rebound = withEndBinding(object.mark, isStart ? "start" : "end", point, modifiers);
            if (rebound !== object.mark) {
              setObjectsState(
                syncBindings(objects.map((o) => (o.id === current.objectId ? { ...o, mark: rebound } : o))),
              );
            }
          }
        }
      }
      // move / handle drags already mutated live; history was pushed at
      // gesture start.
      onDirty?.();
    },
    [objects, toolLocked, addMark, withEndBinding, onDirty, containerAt],
  );

  /**
   * Double-click contract: text → edit it; line/arrow → new text anchored at
   * the clicked point on the connector (bends are edited via the always-
   * visible handles, never a hidden mode); shape → its centered label; empty
   * canvas (select tool) → new text.
   */
  const handleDoubleClick = useCallback(
    (point: Point) => {
      if (editingText) return;
      const hit = objects
        .slice()
        .reverse()
        .find((object) => markHit(object.mark, point));
      if (hit?.mark.kind === "text") {
        setEditingText({
          x: hit.mark.x,
          y: hit.mark.y,
          value: hit.mark.text,
          existingId: hit.id,
          containerId: hit.mark.containerId,
        });
        return;
      }
      if (hit && isLinear(hit.mark)) {
        // Arrow label (Excalidraw's bound text): the label anchors at the
        // polyline's arc-length middle and the stroke breaks around it, so
        // it reads as a note IN the line — never text with a stroke through
        // it. A second double-click edits the existing label.
        setSelectedIds([hit.id]);
        const label = objects.find((object) => object.mark.kind === "text" && object.mark.containerId === hit.id);
        if (label && label.mark.kind === "text") {
          setEditingText({
            x: label.mark.x,
            y: label.mark.y,
            value: label.mark.text,
            existingId: label.id,
            containerId: hit.id,
          });
          return;
        }
        const mid = polylineMidpoint(hit.mark.points);
        setEditingText({ x: mid.x, y: mid.y - lineHeightFor(style.fontSize) / 2, value: "", containerId: hit.id });
        return;
      }
      // A shape hit on its stroke, or a double-click anywhere in a shape's
      // interior, opens its centered label (Excalidraw's container text).
      const shape = hit && isShape(hit.mark) ? hit : containerAt(point);
      if (shape) {
        const label = objects.find((object) => object.mark.kind === "text" && object.mark.containerId === shape.id);
        if (label && label.mark.kind === "text") {
          setEditingText({ x: label.mark.x, y: label.mark.y, value: label.mark.text, existingId: label.id, containerId: shape.id });
        } else {
          const box = markBounds(shape.mark);
          setEditingText({ x: box.x + box.width / 2, y: box.y + box.height / 2, value: "", containerId: shape.id });
        }
        return;
      }
      if (tool === "select" && !hit) {
        setEditingText({ x: point.x, y: point.y, value: "" });
      }
    },
    [editingText, objects, tool, style.fontSize, containerAt],
  );

  /**
   * The escape ladder. Escape is never destructive: it commits text,
   * finalizes an in-progress polyline, cancels an uncommitted draft/marquee,
   * then deselects. Returns false when there was nothing left to de-escalate
   * (callers decide what, if anything, that means).
   */
  const escape = useCallback((): boolean => {
    if (editingText) {
      commitEditingText();
      return true;
    }
    if (multi) {
      finalizeMulti();
      return true;
    }
    if (interaction.current?.type === "draft" || draft) {
      interaction.current = null;
      setDraft(null);
      setBindCandidateId(null);
      return true;
    }
    if (interaction.current?.type === "marquee" || marquee) {
      interaction.current = null;
      setMarquee(null);
      return true;
    }
    if (selectedIds.length > 0) {
      setSelectedIds([]);
      return true;
    }
    return false;
  }, [editingText, multi, draft, marquee, selectedIds, commitEditingText, finalizeMulti]);

  /** Singular selected mark when exactly one id is selected (detailed handles). */
  const selectedMark = useMemo(() => {
    if (selectedIds.length !== 1) return null;
    return objects.find((object) => object.id === selectedIds[0])?.mark ?? null;
  }, [objects, selectedIds]);

  /** First selected id or null — compatibility for callers that still read singular form. */
  const selectedId = selectedIds.length === 1 ? selectedIds[0] : selectedIds.length === 0 ? null : selectedIds[0];

  const beginEditExistingText = useCallback(
    (objectId: string) => {
      const object = objects.find((o) => o.id === objectId);
      if (!object || object.mark.kind !== "text") return;
      setEditingText({
        x: object.mark.x,
        y: object.mark.y,
        value: object.mark.text,
        existingId: objectId,
        containerId: object.mark.containerId,
      });
    },
    [objects],
  );

  return {
    objects,
    counters,
    tool,
    setTool,
    toolLocked,
    setToolLocked,
    style,
    setStyle,
    /** Authoritative multi-selection. */
    selectedIds,
    setSelectedIds: setSelection,
    clearSelection,
    /** Compatibility: first id or null when empty; prefer selectedIds. */
    selectedId,
    setSelectedId,
    selectedMark,
    marquee,
    /** The in-progress mark (drag draft or multi-point polyline). */
    draft: draft ?? multi,
    multiActive: multi !== null,
    editingText,
    setEditingText,
    commitEditingText,
    beginEditExistingText,
    bindCandidateId,
    handlePointerDown,
    handlePointerMove,
    handlePointerUp,
    handleDoubleClick,
    escape,
    finalizeMulti,
    undo,
    redo,
    deleteSelected,
    setObjects,
    lookup,
    insertImageMark,
    addMark,
  };
}
