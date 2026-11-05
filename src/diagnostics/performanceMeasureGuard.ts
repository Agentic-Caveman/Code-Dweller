type MeasureTarget = Pick<Performance, "measure">;

function hasReactDevToolsDetail(value: unknown): value is PerformanceMeasureOptions {
  if (!value || typeof value !== "object" || !("detail" in value)) return false;
  const detail = value.detail;
  return Boolean(detail && typeof detail === "object" && "devtools" in detail);
}

/** Keep React's development-only User Timing metadata from crashing WebView2. */
export function installPerformanceMeasureCloneGuard(target: MeasureTarget = performance): void {
  const nativeMeasure = target.measure.bind(target);

  target.measure = ((name, startOrOptions, endMark) => {
    if (hasReactDevToolsDetail(startOrOptions)) {
      const { detail: _oversizedReactMetadata, ...timingOnly } = startOrOptions;
      return nativeMeasure(name, timingOnly);
    }

    return typeof startOrOptions === "object"
      ? nativeMeasure(name, startOrOptions)
      : nativeMeasure(name, startOrOptions, endMark);
  }) as Performance["measure"];
}
