// Streaming router for the "spoken-first" read-aloud path.
//
// When auto-read-aloud is on, the model is instructed to emit a TTS-friendly
// version of its answer wrapped in ⟦SPOKEN⟧ … ⟦/SPOKEN⟧ *before* the normal
// written answer. This router splits the token stream as it arrives:
//   - text before the block  → visible transcript
//   - text inside the block  → voice engine (spoken), never shown
//   - text after the block   → visible transcript (the normal answer)
// so audio can start streaming while the prose answer is still being written.
//
// Markers can be split across token boundaries, so both scans hold back a
// trailing partial marker until enough characters arrive to decide.

export const SPOKEN_OPEN = "⟦SPOKEN⟧";
export const SPOKEN_CLOSE = "⟦/SPOKEN⟧";

export interface SpokenSentinelSink {
  /** Append text to the visible transcript (prose). */
  onVisible(text: string): void;
  /** Fired once, when the spoken block first opens (start the voice stream). */
  onSpokenStart(): void;
  /** Feed spoken text to the voice engine. */
  onSpokenDelta(text: string): void;
  /** Fired once, when the spoken block closes or the turn ends mid-block. */
  onSpokenEnd(): void;
}

/**
 * Largest k in [1, marker.length-1] such that `s` ends with the first k chars
 * of `marker` — i.e. the length of a trailing partial marker to hold back. A
 * full marker is handled by indexOf before this is consulted, so k never
 * reaches marker.length.
 */
function trailingPartialLen(s: string, marker: string): number {
  const max = Math.min(s.length, marker.length - 1);
  for (let k = max; k > 0; k--) {
    if (s.slice(s.length - k) === marker.slice(0, k)) return k;
  }
  return 0;
}

type Phase = "outside" | "inside" | "after";

export interface SpokenSentinelRouter {
  push(token: string): void;
  /** Flush at end of turn: emit any held text and close an open block. */
  finish(): void;
  /** Whether a spoken block was ever opened (used to decide the fallback). */
  sawSpokenBlock(): boolean;
  /**
   * Discard all router state without emitting anything. Used when mid-stream
   * transport recovery abandons an interrupted pass: held text, an open spoken
   * block and the started flag all belong to abandoned output, so the
   * regenerated pass starts from a clean router. Callers close the audio
   * stream themselves (abort) before resetting.
   */
  reset(): void;
}

export function createSpokenSentinelRouter(sink: SpokenSentinelSink): SpokenSentinelRouter {
  let phase: Phase = "outside";
  let buf = "";
  let started = false;
  // Suppress whitespace at the very start of the visible transcript so a blank
  // line before the ⟦SPOKEN⟧ block (or between the block and the prose) never
  // flashes; cleared once real visible text is emitted.
  let leadingTrimPending = true;

  const emitVisible = (text: string) => {
    let out = text;
    if (leadingTrimPending) {
      out = out.replace(/^\s+/, "");
      if (!out) return;
      leadingTrimPending = false;
    }
    sink.onVisible(out);
  };

  const startIfNeeded = () => {
    if (!started) {
      started = true;
      sink.onSpokenStart();
    }
  };

  const process = () => {
    // Loop because a single token can cross multiple phase boundaries
    // (e.g. contains both the open and close markers).
    for (;;) {
      if (phase === "outside") {
        const idx = buf.indexOf(SPOKEN_OPEN);
        if (idx >= 0) {
          if (idx > 0) emitVisible(buf.slice(0, idx));
          buf = buf.slice(idx + SPOKEN_OPEN.length);
          phase = "inside";
          startIfNeeded();
          continue;
        }
        // No full open marker yet — emit everything except a possible partial.
        const hold = trailingPartialLen(buf, SPOKEN_OPEN);
        if (buf.length > hold) {
          emitVisible(buf.slice(0, buf.length - hold));
          buf = buf.slice(buf.length - hold);
        }
        return;
      }
      if (phase === "inside") {
        const idx = buf.indexOf(SPOKEN_CLOSE);
        if (idx >= 0) {
          if (idx > 0) sink.onSpokenDelta(buf.slice(0, idx));
          buf = buf.slice(idx + SPOKEN_CLOSE.length);
          phase = "after";
          sink.onSpokenEnd();
          continue;
        }
        const hold = trailingPartialLen(buf, SPOKEN_CLOSE);
        if (buf.length > hold) {
          sink.onSpokenDelta(buf.slice(0, buf.length - hold));
          buf = buf.slice(buf.length - hold);
        }
        return;
      }
      // "after": everything remaining is the normal written answer.
      if (buf) {
        emitVisible(buf);
        buf = "";
      }
      return;
    }
  };

  return {
    push(token: string) {
      if (!token) return;
      buf += token;
      process();
    },
    finish() {
      if (phase === "outside") {
        // A held tail that is a genuine partial open marker is dropped (it was
        // never real content); anything else is flushed as visible.
        if (buf && trailingPartialLen(buf, SPOKEN_OPEN) !== buf.length) {
          emitVisible(buf);
        }
        buf = "";
      } else if (phase === "inside") {
        if (buf) {
          sink.onSpokenDelta(buf);
          buf = "";
        }
        phase = "after";
        sink.onSpokenEnd();
      }
    },
    sawSpokenBlock() {
      return started;
    },
    reset() {
      // No sink calls here by design: abandoned output is discarded, never
      // played or shown.
      phase = "outside";
      buf = "";
      started = false;
      leadingTrimPending = true;
    },
  };
}

/**
 * Strip any ⟦SPOKEN⟧ block from finalized answer text, as a belt-and-suspenders
 * pass over the saved content (the live router already hides it). Handles a
 * closed block, an unclosed trailing block, and orphaned markers.
 */
export function stripSpokenBlocks(text: string): string {
  if (!text || !text.includes(SPOKEN_OPEN)) {
    return text?.includes(SPOKEN_CLOSE) ? text.split(SPOKEN_CLOSE).join("") : text;
  }
  let out = text.replace(/⟦SPOKEN⟧[\s\S]*?⟦\/SPOKEN⟧/g, "");
  const openIdx = out.indexOf(SPOKEN_OPEN);
  if (openIdx >= 0) out = out.slice(0, openIdx); // unclosed block → drop to end
  out = out.split(SPOKEN_CLOSE).join(""); // orphaned close markers
  return out.replace(/^\s+/, "");
}
