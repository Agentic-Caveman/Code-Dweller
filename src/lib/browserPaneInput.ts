export type BrowserPaneMouseKind =
  | "move"
  | "leftdown" | "leftup"
  | "rightdown" | "rightup"
  | "middledown" | "middleup"
  | "backdown" | "backup"
  | "forwarddown" | "forwardup"
  | "wheel" | "hwheel" | "leave" | "cancel";

export interface BrowserPaneMouseInput {
  kind: BrowserPaneMouseKind;
  tabId: number;
  x: number;
  y: number;
  wheel: number;
  /** DOM MouseEvent.buttons bitmask: left=1, right=2, middle=4, back=8, forward=16. */
  buttons: number;
  /** shift=1, control=2, alt=4, meta=8. */
  modifiers: number;
}

export interface BrowserPaneContextMenuInput {
  kind: "context-menu";
  tabId: number;
  x: number;
  y: number;
}

export type BrowserPaneInput = BrowserPaneMouseInput | BrowserPaneContextMenuInput;

/**
 * Serializes all forwarded input for one pane. Only adjacent queued moves for
 * the same tab may collapse; button transitions, wheel events, cancellation,
 * and context menus remain distinct and preserve their order.
 */
export class BrowserPaneInputQueue {
  private readonly pending: Array<{ input: BrowserPaneInput; resolves: Array<(sent: boolean) => void> }> = [];
  private processing = false;
  private disposed = false;

  constructor(
    private readonly dispatch: (input: BrowserPaneInput) => Promise<unknown>,
    private readonly currentTabId: () => number | null,
    private readonly onError: (error: unknown, input: BrowserPaneInput) => void = () => undefined,
  ) {}

  activate(): void {
    // StrictMode replays an effect's cleanup/setup without recreating the
    // component's memoized queue. Allow the new setup to reuse this queue.
    this.disposed = false;
  }

  enqueue(input: BrowserPaneInput): Promise<boolean> {
    if (this.disposed) return Promise.resolve(false);
    return new Promise((resolve) => {
      const tail = this.pending[this.pending.length - 1];
      if (input.kind === "move" && tail?.input.kind === "move" && tail.input.tabId === input.tabId) {
        tail.input = input;
        tail.resolves.push(resolve);
      } else {
        this.pending.push({ input, resolves: [resolve] });
      }
      this.drain();
    });
  }

  /** Drop unsent work, but keep a final cancel ordered after any in-flight input. */
  dispose(finalCancel?: BrowserPaneMouseInput): void {
    if (this.disposed) return;
    this.disposed = true;
    for (const pending of this.pending.splice(0)) {
      for (const resolve of pending.resolves) resolve(false);
    }
    if (finalCancel) {
      this.pending.push({ input: finalCancel, resolves: [() => undefined] });
      this.drain();
    }
  }

  private drain(): void {
    if (this.processing || this.pending.length === 0) return;
    this.processing = true;
    void (async () => {
      try {
        let next: (typeof this.pending)[number] | undefined;
        while ((next = this.pending.shift())) {
          if (next.input.kind !== "cancel" && next.input.tabId !== this.currentTabId()) {
            for (const resolve of next.resolves) resolve(false);
            continue;
          }
          let sent = false;
          try {
            await this.dispatch(next.input);
            sent = true;
          } catch (error) {
            try { this.onError(error, next.input); } catch { /* diagnostics must not block later input */ }
          }
          for (const resolve of next.resolves) resolve(sent);
        }
      } finally {
        this.processing = false;
        if (this.pending.length > 0) this.drain();
      }
    })();
  }
}

/** DOM button ids follow PointerEvent.button; use an explicit native event for each button. */
export function mouseButtonKind(button: number, phase: "down" | "up"): BrowserPaneMouseKind | null {
  const kinds: Record<number, readonly [BrowserPaneMouseKind, BrowserPaneMouseKind]> = {
    0: ["leftdown", "leftup"],
    1: ["middledown", "middleup"],
    2: ["rightdown", "rightup"],
    3: ["backdown", "backup"],
    4: ["forwarddown", "forwardup"],
  };
  const pair = kinds[button];
  return pair?.[phase === "down" ? 0 : 1] ?? null;
}

export function mouseButtonTransitions(previousButtons: number, nextButtons: number): BrowserPaneMouseKind[] {
  const transitions: BrowserPaneMouseKind[] = [];
  // MouseEvent.buttons uses bit order left, right, middle, back, forward.
  const buttons: ReadonlyArray<readonly [bit: number, button: number]> = [
    [1, 0], [2, 2], [4, 1], [8, 3], [16, 4],
  ];
  for (const [bit, button] of buttons) {
    if ((previousButtons & bit) === (nextButtons & bit)) continue;
    const kind = mouseButtonKind(button, nextButtons & bit ? "down" : "up");
    if (kind) transitions.push(kind);
  }
  return transitions;
}

/** Modifier bitmask shared with the native mouse-input command. */
export function mouseModifierMask(event: {
  shiftKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  metaKey: boolean;
}): number {
  return (event.shiftKey ? 1 : 0) |
    (event.ctrlKey ? 2 : 0) |
    (event.altKey ? 4 : 0) |
    (event.metaKey ? 8 : 0);
}

/** Convert fractional DOM deltas into 120-unit Windows wheel ticks without losing trackpad motion. */
export class WheelDeltaAccumulator {
  private readonly remainders: Record<"vertical" | "horizontal", number> = {
    vertical: 0,
    horizontal: 0,
  };

  normalize(
    delta: number,
    deltaMode: number,
    viewportLength: number,
    axis: "vertical" | "horizontal",
  ): number {
    if (!Number.isFinite(delta)) return 0;
    // DOM pixel deltas are CSS pixels (100px ≈ one 120-unit tick); line mode
    // carries one DOM line per unit, and page mode uses the viewport dimension.
    const unit = deltaMode === 1 ? 120
      : deltaMode === 2 ? Math.max(1, viewportLength) * 1.2
        : 1.2;
    const total = this.remainders[axis] + delta * unit;
    const ticks = total < 0 ? Math.ceil(total) : Math.floor(total);
    this.remainders[axis] = total - ticks;
    return ticks === 0 ? 0 : ticks;
  }

  reset(): void {
    this.remainders.vertical = 0;
    this.remainders.horizontal = 0;
  }
}
