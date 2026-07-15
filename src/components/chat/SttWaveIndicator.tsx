// Live speech-capture indicator shown under the composer while the mic is
// recording (or a transcript is being decoded). A row of bars in the app's mode
// accent colour: flat/quiet when no speech is detected, rising dynamically as
// the input level climbs. Purely presentational — driven by the 0..1 `level`
// the mic capture reports per audio frame.

// Per-bar weights give the row a symmetric "waveform" silhouette (tallest in the
// middle) so louder input reads as a wave rather than a flat block.
const BAR_WEIGHTS = [0.35, 0.55, 0.8, 1, 0.8, 0.55, 0.35, 0.6, 0.4];

export function SttWaveIndicator({
  recording,
  busy,
  level,
}: {
  recording: boolean;
  busy: boolean;
  level: number;
}) {
  if (!recording && !busy) return null;
  const active = recording && level > 0.04;
  const label = busy ? "Transcribing…" : active ? "Listening…" : "Listening";

  return (
    <div
      data-stt-indicator="true"
      data-stt-active={active}
      data-stt-busy={busy}
      className="mb-2 flex items-center gap-2 text-[var(--mode-accent)]"
    >
      <span
        aria-hidden
        className="flex h-4 items-center gap-[3px]"
      >
        {BAR_WEIGHTS.map((weight, index) => {
          // Idle → a short flat baseline; speech → bars scale with level × weight.
          // The transition smooths the ~4 Hz frame cadence into a fluid wave.
          const min = 3;
          const height = busy
            ? min + weight * 6
            : min + Math.min(1, level * weight * 1.4) * 13;
          return (
            <span
              key={index}
              data-stt-bar={index}
              className={busy ? "w-[2.5px] rounded-full animate-pulse" : "w-[2.5px] rounded-full transition-[height] duration-200 ease-out"}
              style={{
                height: `${height}px`,
                backgroundColor: "currentColor",
                opacity: active || busy ? 0.95 : 0.5,
              }}
            />
          );
        })}
      </span>
      <span className="text-[11px] font-semibold uppercase tracking-[0.6px] opacity-80">
        {label}
      </span>
    </div>
  );
}
