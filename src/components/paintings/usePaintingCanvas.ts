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

type LinearMark = Extract<Mark, { kind: "arrow" | "line" }>;

type Interaction =
  | { type: "draft"; mark: Mark; moved: boolean }
  | { type: "move"; last: Point; moved: boolean }
  | { type: "handle"; objectId: string; handle: Handle }
  | null;

function makeObjectId(existingCount: number): string {
  return `obj-${Date.now().toString(36)}-${existingCount}-${Math.floor(Math.random() * 1e4)}`;
}

function normalizedRect(a: Point, b: Point) {
  return { x: Math.min(a.x, b.x), y: Math.min(a.y, b.y), width: Math.abs(a.x - b.x), height: Math.abs(a.y - b.y) };
}


/**
 * Shared drawing engine for the Paint the Cave overlay and the Cave Wall
 * editor. Callers pass frame-space points (already un-transformed from screen
 * or camera space) plus pointer modifiers; the engine owns objects, drafts,
 * multi-point drawing, selection, point editing, bindings, style, and
 * undo/redo.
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
}) {
  const [objects, setObjectsState] = useState<PaintingObject[]>(initial.objects ?? []);
  const [counters, setCounters] = useState<LabelCounters>(initial.counters ?? {});
  const [tool, setToolState] = useState<PaintingTool>("pen");
  const [toolLocked, setToolLocked] = useState(false);
  const [style, setStyleState] = useState<MarkStyle>(DEFAULT_STYLE);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [draft, setDraft] = useState<Mark | null>(null);
  const [multi, setMulti] = useState<LinearMark | null>(null);
  const [editingText, setEditingText] = useState<EditingText | null>(null);
  const [bindCandidateId, setBindCandidateId] = useState<string | null>(null);

  const interaction = useRef<Interaction>(null);
  const pendingText = useRef<Point | null>(null);
  const undoStack = useRef<PaintingObject[][]>([]);
  const redoStack = useRef<PaintingObject[][]>([]);
  const onDirty = initial.onDirty;
  const zoom = initial.zoom ?? 1;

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

  const undo = useCallback(() => {
    const previous = undoStack.current.pop();
    if (!previous) return;
    redoStack.current.push(objects);
    setObjectsState(previous);
    setSelectedId(null);
    setDraft(null);
    setMulti(null);
    interaction.current = null;
    onDirty?.();
  }, [objects, onDirty]);

  const redo = useCallback(() => {
    const next = redoStack.current.pop();
    if (!next) return;
    undoStack.current.push(objects);
    setObjectsState(next);
    setSelectedId(null);
    setDraft(null);
    setMulti(null);
    interaction.current = null;
    onDirty?.();
  }, [objects, onDirty]);

  const deleteSelected = useCallback(() => {
    if (!selectedId) return;
    commit(objects.filter((object) => object.id !== selectedId));
    setSelectedId(null);
  }, [selectedId, objects, commit]);

  const setObjects = useCallback((next: PaintingObject[], nextCounters?: LabelCounters) => {
    undoStack.current = [];
    redoStack.current = [];
    setObjectsState(next);
    if (nextCounters) setCounters(nextCounters);
    setSelectedId(null);
    setDraft(null);
    setMulti(null);
    setEditingText(null);
    setBindCandidateId(null);
  }, []);

  /** Style changes apply to the next mark AND to the current selection. */
  const setStyle = useCallback(
    (patch: Partial<MarkStyle>) => {
      setStyleState((current) => ({ ...current, ...patch }));
      if (!selectedId) return;
      const target = objects.find((object) => object.id === selectedId);
      if (!target || target.mark.kind === "redact") return;
      commit(
        objects.map((object) =>
          object.id === selectedId && object.mark.kind !== "redact"
            ? { ...object, mark: { ...object.mark, style: { ...object.mark.style, ...patch } } }
            : object,
        ),
      );
    },
    [selectedId, objects, commit],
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
      setSelectedId(id);
    }
  }, [multi, withEndBinding, addMark, toolLocked]);

  /** Switching tools mid-polyline finalizes it — never strands or drops it. */
  const setTool = useCallback(
    (next: PaintingTool) => {
      if (multi) finalizeMulti();
      setToolState(next);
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

        const selected = objects.find((object) => object.id === selectedId);
        if (selected) {
          const handle = hitHandle(handlesFor(selected.mark, { zoom }), point, tolerance);
          if (handle && handle.type === "midpoint" && isLinear(selected.mark)) {
            // Grabbing a straight arrow's midpoint inserts THE bend point and
            // drags it immediately (points go 2 → 3, never more).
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
        const hit = hitTestMarks(
          objects.map((object) => object.mark),
          point,
        );
        if (hit >= 0) {
          setSelectedId(objects[hit].id);
          undoStack.current.push(objects);
          redoStack.current = [];
          interaction.current = { type: "move", last: point, moved: false };
        } else {
          setSelectedId(null);
          interaction.current = null;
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
      interaction.current = { type: "draft", mark, moved: false };
      setDraft(mark);
    },
    [editingText, multi, tool, objects, selectedId, zoom, style, commitEditingText, finalizeMulti, onDirty],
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
          next = { ...mark, ...normalizedRect({ x: mark.x, y: mark.y }, point) } as Mark;
        }
        interaction.current = { type: "draft", mark: next, moved: true };
        setDraft(next);
        return;
      }

      if (current.type === "move") {
        const dx = point.x - current.last.x;
        const dy = point.y - current.last.y;
        interaction.current = { type: "move", last: point, moved: true };
        replaceLive(
          objects.map((object) =>
            object.id === selectedId ? { ...object, mark: translated(object.mark, dx, dy) } : object,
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
            if (current.handle.type === "resize" && (isShape(mark) || mark.kind === "redact")) {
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
    [multi, objects, selectedId, bindCandidateFor, replaceLive],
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
          setTool("select");
          setSelectedId(id);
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
    [objects, toolLocked, addMark, withEndBinding, onDirty],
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
        setSelectedId(hit.id);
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
   * finalizes an in-progress polyline, cancels an uncommitted draft, then
   * deselects. Returns false when there was nothing left to de-escalate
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
    if (selectedId) {
      setSelectedId(null);
      return true;
    }
    return false;
  }, [editingText, multi, draft, selectedId, commitEditingText, finalizeMulti]);

  const selectedMark = useMemo(
    () => objects.find((object) => object.id === selectedId)?.mark ?? null,
    [objects, selectedId],
  );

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
    selectedId,
    setSelectedId,
    selectedMark,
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
  };
}
