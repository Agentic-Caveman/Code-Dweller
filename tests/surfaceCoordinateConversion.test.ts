import { describe, expect, test } from "bun:test";
import {
  clientToFrame,
  clientToLogicalSurface,
  logicalSurfaceCenter,
  renderedDeltaToLogical,
  type Camera2,
  type SurfaceMetrics,
  viewportInFrame,
  zoomCameraAtLogicalCursor,
} from "../src/components/paintings/surfaceCoordinateConversion";

/** Simulate element metrics under CSS UI zoom: rect scales by uiZoom, client* stay layout. */
function metricsAtUiZoom(
  layout: { left: number; top: number; width: number; height: number },
  uiZoom: number,
): SurfaceMetrics {
  return {
    rectLeft: layout.left * uiZoom,
    rectTop: layout.top * uiZoom,
    rectWidth: layout.width * uiZoom,
    rectHeight: layout.height * uiZoom,
    clientWidth: layout.width,
    clientHeight: layout.height,
  };
}

const UI_ZOOMS = [0.7, 1.0, 1.5] as const;
const CAMERA_ZOOMS = [0.25, 0.75, 0.93, 1.0, 2.0] as const;

const LAYOUT = { left: 60, top: 48, width: 1000, height: 700 };

function cam(zoom: number, x = 40, y = 40): Camera2 {
  return { x, y, zoom };
}

describe("surface coordinate conversion — UI × camera zoom matrix", () => {
  for (const ui of UI_ZOOMS) {
    for (const cz of CAMERA_ZOOMS) {
      const label = `ui=${Math.round(ui * 100)}% cam=${Math.round(cz * 100)}%`;

      test(`${label}: point placement (client → frame)`, () => {
        const m = metricsAtUiZoom(LAYOUT, ui);
        const camera = cam(cz);
        // Logical surface point we intend: (200, 150)
        const logical = { x: 200, y: 150 };
        // Rendered client that maps to that logical under UI zoom:
        const clientX = m.rectLeft + (logical.x / m.clientWidth) * m.rectWidth;
        const clientY = m.rectTop + (logical.y / m.clientHeight) * m.rectHeight;
        const frame = clientToFrame(clientX, clientY, m, camera);
        expect(frame.x).toBeCloseTo((logical.x - camera.x) / camera.zoom, 8);
        expect(frame.y).toBeCloseTo((logical.y - camera.y) / camera.zoom, 8);
      });

      test(`${label}: lines/arrows endpoints stay consistent`, () => {
        const m = metricsAtUiZoom(LAYOUT, ui);
        const camera = cam(cz, 10, 20);
        const aClient = {
          x: m.rectLeft + 0.1 * m.rectWidth,
          y: m.rectTop + 0.2 * m.rectHeight,
        };
        const bClient = {
          x: m.rectLeft + 0.8 * m.rectWidth,
          y: m.rectTop + 0.9 * m.rectHeight,
        };
        const a = clientToFrame(aClient.x, aClient.y, m, camera);
        const b = clientToFrame(bClient.x, bClient.y, m, camera);
        const la = clientToLogicalSurface(aClient.x, aClient.y, m);
        const lb = clientToLogicalSurface(bClient.x, bClient.y, m);
        expect(b.x - a.x).toBeCloseTo((lb.x - la.x) / camera.zoom, 8);
        expect(b.y - a.y).toBeCloseTo((lb.y - la.y) / camera.zoom, 8);
      });

      test(`${label}: drag / pan deltas use logical scale`, () => {
        const m = metricsAtUiZoom(LAYOUT, ui);
        // 50 rendered px drag
        const d = renderedDeltaToLogical(50, -30, m);
        expect(d.x).toBeCloseTo(50 / ui, 8);
        expect(d.y).toBeCloseTo(-30 / ui, 8);
        // After pan, camera moves by logical delta (not rendered)
        const camera0 = cam(cz);
        const camera1 = { ...camera0, x: camera0.x + d.x, y: camera0.y + d.y };
        // Same rendered client should map to same frame after compensating pan... 
        // actually pan moves world: frame = (logical - cam) / z
        const clientX = m.rectLeft + 0.4 * m.rectWidth;
        const clientY = m.rectTop + 0.3 * m.rectHeight;
        const f0 = clientToFrame(clientX, clientY, m, camera0);
        const f1 = clientToFrame(clientX, clientY, m, camera1);
        expect(f1.x).toBeCloseTo(f0.x - d.x / cz, 8);
        expect(f1.y).toBeCloseTo(f0.y - d.y / cz, 8);
      });

      test(`${label}: resize handle motion scales with camera zoom only in frame`, () => {
        const m = metricsAtUiZoom(LAYOUT, ui);
        const camera = cam(cz);
        const p0 = clientToFrame(m.rectLeft + 100 * ui, m.rectTop + 100 * ui, m, camera);
        const p1 = clientToFrame(m.rectLeft + 140 * ui, m.rectTop + 120 * ui, m, camera);
        // 40×20 logical px → frame delta / zoom
        expect(p1.x - p0.x).toBeCloseTo(40 / cz, 6);
        expect(p1.y - p0.y).toBeCloseTo(20 / cz, 6);
      });

      test(`${label}: text origin placement`, () => {
        const m = metricsAtUiZoom(LAYOUT, ui);
        const camera = cam(cz, 0, 0);
        const clientX = m.rectLeft + 0.25 * m.rectWidth;
        const clientY = m.rectTop + 0.5 * m.rectHeight;
        const frame = clientToFrame(clientX, clientY, m, camera);
        expect(frame.x).toBeCloseTo((0.25 * LAYOUT.width) / cz, 8);
        expect(frame.y).toBeCloseTo((0.5 * LAYOUT.height) / cz, 8);
      });

      test(`${label}: cursor-anchored wheel zoom keeps frame point under cursor`, () => {
        const m = metricsAtUiZoom(LAYOUT, ui);
        let camera = cam(cz, 80, 60);
        const clientX = m.rectLeft + 0.55 * m.rectWidth;
        const clientY = m.rectTop + 0.4 * m.rectHeight;
        const logical = clientToLogicalSurface(clientX, clientY, m);
        const before = clientToFrame(clientX, clientY, m, camera);
        camera = zoomCameraAtLogicalCursor(camera, logical, 1.1);
        const after = clientToFrame(clientX, clientY, m, camera);
        expect(after.x).toBeCloseTo(before.x, 8);
        expect(after.y).toBeCloseTo(before.y, 8);
        camera = zoomCameraAtLogicalCursor(camera, logical, 0.9);
        const after2 = clientToFrame(clientX, clientY, m, camera);
        expect(after2.x).toBeCloseTo(before.x, 8);
        expect(after2.y).toBeCloseTo(before.y, 8);
      });

      test(`${label}: toolbar zoom uses logical client center`, () => {
        const m = metricsAtUiZoom(LAYOUT, ui);
        const center = logicalSurfaceCenter(m);
        expect(center.x).toBe(LAYOUT.width / 2);
        expect(center.y).toBe(LAYOUT.height / 2);
        // Must NOT equal rendered half-rect when uiZoom ≠ 1
        if (ui !== 1) {
          expect(center.x).not.toBeCloseTo(m.rectWidth / 2, 5);
        }
        let camera = cam(cz, 40, 40);
        const before = {
          x: (center.x - camera.x) / camera.zoom,
          y: (center.y - camera.y) / camera.zoom,
        };
        camera = zoomCameraAtLogicalCursor(camera, center, 1.1);
        const after = {
          x: (center.x - camera.x) / camera.zoom,
          y: (center.y - camera.y) / camera.zoom,
        };
        expect(after.x).toBeCloseTo(before.x, 8);
        expect(after.y).toBeCloseTo(before.y, 8);
      });

      test(`${label}: apparent pan distance matches logical delta / zoom`, () => {
        const m = metricsAtUiZoom(LAYOUT, ui);
        const d = renderedDeltaToLogical(ui * 100, 0, m); // 100 logical px
        expect(d.x).toBeCloseTo(100, 8);
        const camera = cam(cz);
        const frameShift = d.x / camera.zoom;
        expect(frameShift).toBeCloseTo(100 / cz, 8);
      });

      test(`${label}: repeated zoom-cycle has no cumulative drift`, () => {
        const m = metricsAtUiZoom(LAYOUT, ui);
        let camera = cam(cz, 55, 33);
        const clientX = m.rectLeft + 0.33 * m.rectWidth;
        const clientY = m.rectTop + 0.66 * m.rectHeight;
        const logical = clientToLogicalSurface(clientX, clientY, m);
        const originCam = { ...camera };
        const originFrame = clientToFrame(clientX, clientY, m, camera);
        const factors = [1.1, 1.1, 0.9, 0.9, 1.1, 0.9, 1.1, 0.9, 0.9, 1.1];
        for (const f of factors) {
          camera = zoomCameraAtLogicalCursor(camera, logical, f);
        }
        // Net factor product
        const net = factors.reduce((a, b) => a * b, 1);
        expect(camera.zoom).toBeCloseTo(
          Math.min(3, Math.max(0.15, originCam.zoom * net)),
          6,
        );
        const finalFrame = clientToFrame(clientX, clientY, m, camera);
        expect(finalFrame.x).toBeCloseTo(originFrame.x, 6);
        expect(finalFrame.y).toBeCloseTo(originFrame.y, 6);
      });

      test(`${label}: import viewport uses logical client dimensions`, () => {
        const m = metricsAtUiZoom(LAYOUT, ui);
        const camera = cam(cz, 40, 40);
        const vp = viewportInFrame(m, camera);
        expect(vp.width).toBeCloseTo(LAYOUT.width / cz, 8);
        expect(vp.height).toBeCloseTo(LAYOUT.height / cz, 8);
        expect(vp.x).toBeCloseTo(-40 / cz, 8);
        expect(vp.y).toBeCloseTo(-40 / cz, 8);
        // Not based on rendered rect width when ui ≠ 1
        if (ui !== 1) {
          expect(vp.width).not.toBeCloseTo(m.rectWidth / cz, 5);
        }
      });
    }
  }
});

describe("conversion invariants", () => {
  test("zero-size rect falls back to scale 1", () => {
    const m: SurfaceMetrics = {
      rectLeft: 0,
      rectTop: 0,
      rectWidth: 0,
      rectHeight: 0,
      clientWidth: 800,
      clientHeight: 600,
    };
    const d = renderedDeltaToLogical(10, 10, m);
    expect(d.x).toBe(10);
    expect(d.y).toBe(10);
  });

  test("no fixed offsets: origin client maps with pure formula", () => {
    const m = metricsAtUiZoom(LAYOUT, 1.5);
    const camera = cam(1, 0, 0);
    const f = clientToFrame(m.rectLeft, m.rectTop, m, camera);
    expect(f.x).toBeCloseTo(0, 10);
    expect(f.y).toBeCloseTo(0, 10);
  });
});
