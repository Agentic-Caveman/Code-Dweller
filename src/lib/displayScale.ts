// The neutral UI zoom is now based on a 1440-logical-pixel display. On a 4K
// display at 100% OS scaling the same user preference applies 1.5x WebView zoom.
const DESIGN_LOGICAL_HEIGHT = 1440;
// Keep the old normalization bounds proportional to the new baseline.
const MIN_DISPLAY_NORMALIZATION = 0.6;
const MAX_DISPLAY_NORMALIZATION = 2.25;
const PREVIOUS_DESIGN_LOGICAL_HEIGHT = 2160;

function round(value: number, places = 4): number {
  const factor = 10 ** places;
  return Math.round(value * factor) / factor;
}

/**
 * Normalize the app's 1440px-tall design canvas onto the monitor that actually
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

/** Translate the v2 preference (relative to 2160 logical pixels) to the v3
 * preference (relative to 1440 logical pixels) without resizing existing users.
 * Fresh installs begin at 1.0 instead; only persisted v2 values are migrated. */
export function relativeZoomForPreviousBaseline(preference: number): number {
  return preference * DESIGN_LOGICAL_HEIGHT / PREVIOUS_DESIGN_LOGICAL_HEIGHT;
}

/** Preserve the old absolute WebView size when upgrading to relative zoom. */
export function relativeZoomForLegacyAbsolute(
  absoluteZoom: number,
  displayNormalization: number,
): number {
  if (!Number.isFinite(displayNormalization) || displayNormalization <= 0) return absoluteZoom;
  return absoluteZoom / displayNormalization;
}

