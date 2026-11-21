import { act } from "react";
import TestRenderer from "react-test-renderer";
import { describe, expect, it } from "vitest";
import { usePaintingCanvas, type PaintingTool } from "./usePaintingCanvas";

type CanvasApi = ReturnType<typeof usePaintingCanvas>;
const modifiers = { ctrlKey: false, altKey: false };

async function exerciseDrag(
  tool: PaintingTool,
  start: { x: number; y: number },
  moves: Array<{ x: number; y: number }>,
) {
  let canvas!: CanvasApi;
  const Probe = () => {
    canvas = usePaintingCanvas({ initialTool: tool });
    return null;
  };
  let view!: TestRenderer.ReactTestRenderer;
  await act(async () => { view = TestRenderer.create(<Probe />); });
  await act(async () => { canvas.handlePointerDown(start, modifiers); });
  for (const move of moves) {
    await act(async () => { canvas.handlePointerMove(move, modifiers); });
  }
  const draft = canvas.draft;
  await act(async () => { canvas.handlePointerUp(moves[moves.length - 1]!, modifiers); });
  const committed = canvas.objects.map((object) => object.mark);
  await act(async () => { view.unmount(); });
  return { draft, committed };
}

describe("rectangle-like drawing drags", () => {
  for (const tool of ["rect", "ellipse", "diamond", "redact"] as const) {
    it(`${tool}: keeps the original right corner fixed throughout a right-to-left drag`, async () => {
      const result = await exerciseDrag(tool, { x: 1400, y: 180 }, [
        { x: 1050, y: 400 },
        { x: 650, y: 650 },
        { x: 100, y: 780 },
      ]);
      const expected = { x: 100, y: 180, width: 1300, height: 600 };
      expect(result.draft).toMatchObject(expected);
      expect(result.committed).toHaveLength(1);
      expect(result.committed[0]).toMatchObject({ kind: tool, ...expected });
    });
  }

  it("still draws left-to-right and top-to-bottom", async () => {
    const result = await exerciseDrag("rect", { x: 100, y: 180 }, [
      { x: 450, y: 350 },
      { x: 1400, y: 780 },
    ]);
    expect(result.committed[0]).toMatchObject({
      kind: "rect", x: 100, y: 180, width: 1300, height: 600,
    });
  });

  it("keeps the starting bottom corner when dragging up-left and crossing it again", async () => {
    const result = await exerciseDrag("rect", { x: 900, y: 900 }, [
      { x: 400, y: 400 },
      { x: 1000, y: 200 },
      { x: 100, y: 100 },
    ]);
    expect(result.committed[0]).toMatchObject({
      kind: "rect", x: 100, y: 100, width: 800, height: 800,
    });
  });
});
