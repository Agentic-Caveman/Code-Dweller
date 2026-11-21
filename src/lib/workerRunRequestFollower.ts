/**
 * Event-driven request follower for a delegated worker surface.
 *
 * A worker's active request is backend-owned truth that reaches the renderer
 * through the AgentRun roster, which is reloaded on every `agentRunsChanged`.
 * A worker surface must FOLLOW that truth — attach to the request the roster
 * currently names and detach the previous request's listeners when it changes —
 * instead of trusting a prop that can legitimately be one event behind, and
 * instead of re-running a mount effect (and re-reading the whole transcript) to
 * do it. The conversation component and its store are never remounted by a
 * request transition; only the attachment underneath them switches.
 *
 * The follower owns only the DECISION: which request should be attached, when
 * that answer changed, and how concurrent evaluations collapse into one. The
 * caller owns the listeners themselves; `detach` is invoked before every switch
 * so an obsolete request's listeners can never outlive the request they name,
 * and `dispose` invalidates every in-flight attach so a superseded one can
 * neither register listeners nor claim the attachment slot afterwards.
 */

export interface WorkerActiveRequest {
  requestId: string;
  messageId: string;
}

/** A raw roster read: either id may be empty, which reads as "nothing live". */
export interface WorkerActiveRequestRead {
  requestId: string;
  messageId: string;
}

/** Handed to every attach so an async body can detect its own supersession. */
export interface WorkerAttachContext {
  /**
   * True while this attach is still the follower's latest decision and the
   * follower has not been disposed. An attach that awaits anything must
   * re-check this after every await: resuming after a newer decision and
   * registering listeners (or claiming the attachment slot) for a request the
   * roster already left behind is exactly the retained-obsolete-attachment bug.
   */
  isCurrent: () => boolean;
}

export interface WorkerRunRequestFollowerCallbacks {
  /** The roster's current answer for this run. */
  readActiveRequest: () => WorkerActiveRequestRead;
  /**
   * Pull the authoritative roster before deciding. Called once per follower:
   * afterwards every evaluation is triggered BY a roster change, so the store
   * already holds fresher data than a second read would return.
   */
  refreshRoster: () => Promise<void>;
  /** Release every listener/attachment held for the previous request. */
  detach: () => void;
  /** Attach to the request the roster now names (both ids non-empty). */
  attach: (request: WorkerActiveRequest, context: WorkerAttachContext) => Promise<void>;
  /** The roster names no live request: stand down and converge durably. */
  standDown: (read: WorkerActiveRequestRead) => Promise<void>;
  onError?: (error: unknown) => void;
}

export interface WorkerRunRequestFollower {
  /** Evaluate now: initial mount, a roster change, or a wake-up. */
  follow: () => Promise<void>;
  /** The request id currently attached, or null while stood down. */
  attachedRequestId: () => string | null;
  /** Stop following and invalidate every in-flight attach. */
  dispose: () => void;
}

/**
 * Maximum attach passes per follow burst. A pass that actually switches is rare
 * (one per request transition); the bound exists only so a pathological event
 * storm cannot pin the loop open. A dropped requeue is harmless — the next
 * roster event re-evaluates.
 */
const MAX_FOLLOW_PASSES = 8;

const KEY_SEPARATOR = "\u0000";

export function createWorkerRunRequestFollower(
  callbacks: WorkerRunRequestFollowerCallbacks,
): WorkerRunRequestFollower {
  let disposed = false;
  let refreshedOnce = false;
  /**
   * Whether the follower has CONVERGED to `convergedKey` — attached to it, or
   * stood down onto it. Distinct from "has evaluated": the very first
   * evaluation must act even when the roster already reads "nothing live"
   * (a first open of an already-finished run must stand down and converge, not
   * silently skip because the attached key happens to start at null too).
   */
  let converged = false;
  let convergedKey: string | null = null;
  let attachEpoch = 0;
  let running = false;
  let requeue = false;
  let inFlight: Promise<void> = Promise.resolve();

  const keyOf = (read: WorkerActiveRequestRead): string | null => {
    const requestId = read.requestId.trim();
    const messageId = read.messageId.trim();
    return requestId && messageId ? `${requestId}${KEY_SEPARATOR}${messageId}` : null;
  };

  const follow = (): Promise<void> => {
    if (disposed) return Promise.resolve();
    if (running) {
      requeue = true;
      return inFlight;
    }
    running = true;
    inFlight = (async () => {
      try {
        for (let pass = 0; pass < MAX_FOLLOW_PASSES && !disposed; pass += 1) {
          requeue = false;
          const desiredKey = keyOf(callbacks.readActiveRequest());
          if (converged && desiredKey === convergedKey) break;
          if (!refreshedOnce) {
            refreshedOnce = true;
            await callbacks.refreshRoster();
            if (disposed) break;
          }
          const latest = callbacks.readActiveRequest();
          const latestKey = keyOf(latest);
          if (converged && latestKey === convergedKey) break;
          // Detach BEFORE switching: an obsolete request's listeners must not
          // outlive the request they name, even for the span of an attach.
          callbacks.detach();
          if (!latestKey) {
            await callbacks.standDown(latest);
            convergedKey = null;
            converged = true;
          } else {
            const epoch = ++attachEpoch;
            const context: WorkerAttachContext = {
              isCurrent: () => !disposed && epoch === attachEpoch,
            };
            try {
              await callbacks.attach(latest, context);
            } catch (error) {
              // The attachment did not land: forget it, so the next roster
              // event retries instead of remembering the failure as done.
              converged = false;
              convergedKey = null;
              throw error;
            }
            if (!context.isCurrent()) {
              // The attach body observed its own supersession/disposal and
              // registered nothing: do not record this request as attached.
              break;
            }
            convergedKey = latestKey;
            converged = true;
          }
        }
      } catch (error) {
        callbacks.onError?.(error);
      } finally {
        running = false;
      }
      if (requeue && !disposed) void follow();
    })();
    return inFlight;
  };

  return {
    follow,
    attachedRequestId: () => {
      if (!converged || !convergedKey) return null;
      const separator = convergedKey.indexOf(KEY_SEPARATOR);
      return separator === -1 ? convergedKey : convergedKey.slice(0, separator);
    },
    dispose: () => {
      disposed = true;
      // Any attach still awaiting its context sees isCurrent() flip false.
      attachEpoch += 1;
    },
  };
}
