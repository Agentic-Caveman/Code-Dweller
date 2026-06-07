const CONTEXT_RING_CIRCUMFERENCE = 67.5;

export interface ContextRingMetrics {
  percent: number;
  clampedPercent: number;
  label: string;
  strokeDasharray: number;
  strokeDashoffset: number;
}

export function contextPercent(contextSize: number, max: number): number {
  return max > 0 ? Math.round((contextSize / max) * 100) : 0;
}

export function contextRingMetrics(contextSize: number, max: number): ContextRingMetrics {
  const percent = contextPercent(contextSize, max);
  const clampedPercent = Math.min(Math.max(percent, 0), 100);
  return {
    percent,
    clampedPercent,
    label: String(percent),
    strokeDasharray: CONTEXT_RING_CIRCUMFERENCE,
    strokeDashoffset: CONTEXT_RING_CIRCUMFERENCE * (1 - clampedPercent / 100),
  };
}
