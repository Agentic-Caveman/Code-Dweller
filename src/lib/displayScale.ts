const DESIGN_LOGICAL_HEIGHT = 2160;
const MIN_DISPLAY_NORMALIZATION = 0.4;
const MAX_DISPLAY_NORMALIZATION = 1.5;

function round(value: number, places = 4): number {
  const factor = 10 ** places;
  return Math.round(value * factor) / factor;
}

/**
 * Normalize the app's 2160px-tall design canvas onto the monitor that actually
 * owns the window. Tauri reports physical pixels plus the OS scale factor, so
 * dividing those gives the monitor's usable logical height without depending
 * on WebView zoom/devicePixelRatio (which changes when Code Dweller zooms).
 */
export function displayNormalizationForMonitor(
  physicalHeight: number,
  scaleFactor: number,
): number {
  if (!Number.isFinite(physicalHeight) || physicalHeight <= 0) return 1;
  if (!Number.isFinite(scaleFactor) || scaleFactor <= 0) return 1;
  const logicalHeight = physicalHeight / scaleFactor;
  return round(
    Math.min(
      MAX_DISPLAY_NORMALIZATION,
      Math.max(MIN_DISPLAY_NORMALIZATION, logicalHeight / DESIGN_LOGICAL_HEIGHT),
    ),
  );
}

/** Preserve the old absolute WebView size when upgrading to relative zoom. */
export function relativeZoomForLegacyAbsolute(
  absoluteZoom: number,
  displayNormalization: number,
): number {
  if (!Number.isFinite(displayNormalization) || displayNormalization <= 0) return absoluteZoom;
  return absoluteZoom / displayNormalization;
}

