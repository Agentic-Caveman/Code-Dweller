import { useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import { inferenceFailureMessage } from "../lib/inferenceFailureMessage";

interface ErrorMeta {
  message: string;
  recovery: string | null;
}

interface ActiveNotification {
  id: string;
  module: string;
  code: string;
  message: string;
  fullMessage: string;
  recovery: string | null;
}

const DISMISS_AFTER_MS = 15000;
const READY_EVENT = "codedweller:error-notification-ready";

const ERROR_META: Record<string, ErrorMeta> = {
  INFERENCE_CRASH: {
    message: "The local model stopped responding.",
    recovery: "Reload the model from Model Control Center.",
  },
  MODEL_LOAD_FAILED: {
    message: "The model could not be loaded.",
    recovery: "Check that the model file exists and is not corrupted.",
  },
  MODEL_NOT_FOUND: {
    message: "The model file is missing.",
    recovery: "Choose another model or download it again.",
  },
  MODEL_OOM: {
    message: "There is not enough VRAM for this model.",
    recovery: "Try a smaller quantization or reduce context size.",
  },
  LOCAL_MODEL_CAPACITY_EXHAUSTED: {
    message: "The local model has no available VRAM capacity for this request.",
    recovery: "Finish another local run, unload a model, or reduce context/model size.",
  },
  PROCESS_CRASH: {
    message: "A background process crashed.",
    recovery: "Restart the process from the relevant panel.",
  },
  SNAPSHOT_FAILED: {
    message: "Code Dweller could not save a snapshot.",
    recovery: "Check disk space and retry before mutating state.",
  },
  TOOL_EXEC_FAILED: {
    message: "A tool failed to execute.",
    recovery: "Open the console for command output and retry if the state is still valid.",
  },
  SANDBOX_VIOLATION: {
    message: "A tool tried to cross the sandbox boundary.",
    recovery: "The action was blocked; grant explicit permission if the path is intended.",
  },
  SESSION_WRITE_FAILED: {
    message: "The session could not be saved.",
    recovery: "Check disk space under the active data root.",
  },
  GRAPH_WRITE_FAILED: {
    message: "Memory could not be updated.",
    recovery: "Check the knowledge graph store under the active data root.",
  },
  UNKNOWN: {
    message: "Something went wrong.",
    recovery: null,
  },
};

function resolveErrorMeta(code: string, rawMessage: string, failureCode?: string, resetAt?: string): ErrorMeta {
  const cleanMessage = failureCode
    ? inferenceFailureMessage(rawMessage, { failureCode, resetAt } as import("../ipc/inference").InferenceErrorPayload)
    : cleanErrorMessage(rawMessage);
  const meta = ERROR_META[code];
  if (!meta) return { message: cleanMessage || ERROR_META.UNKNOWN.message, recovery: null };
  return cleanMessage && cleanMessage !== meta.message
    ? { ...meta, message: `${meta.message} ${cleanMessage}` }
    : meta;
}

const MESSAGE_TRUNCATE_AT = 180;

function fullErrorMessage(rawMessage: string) {
  const firstLine = rawMessage
    .split(/\r?\n/)
    .map((line) => line.trim())
    .find(Boolean);
  if (!firstLine || firstLine.startsWith("{") || firstLine.startsWith("[")) return "";
  return firstLine.replace(/^Error:\s*/i, "").replace(/\s+/g, " ");
}

function cleanErrorMessage(rawMessage: string) {
  const normalized = fullErrorMessage(rawMessage);
  return normalized.length > MESSAGE_TRUNCATE_AT
    ? `${normalized.slice(0, MESSAGE_TRUNCATE_AT)}…`
    : normalized;
}

function getErrorFields(event: ExecutionEvent) {
  return {
    module: typeof event.module === "string" ? event.module : "unknown",
    code: typeof event.code === "string" ? event.code : "UNKNOWN",
    message: typeof event.message === "string" ? event.message : "",
    failureCode: typeof event.failureCode === "string" ? event.failureCode : undefined,
    resetAt: typeof event.resetAt === "string" ? event.resetAt : undefined,
  };
}

export function ErrorNotification() {
  const [notifications, setNotifications] = useState<ActiveNotification[]>([]);
  const timers = useRef<Map<string, ReturnType<typeof setTimeout>>>(new Map());
  // The event listener is registered once, so it cannot read `notifications`
  // from its own closure. This mirror is what it checks for a live duplicate,
  // and it is updated synchronously on every add and dismiss rather than being
  // assigned from state during render -- two events can arrive in the same
  // tick, before React has re-rendered, and both must not decide the tray is
  // empty.
  const notificationsRef = useRef<ActiveNotification[]>([]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let active = true;

    document.body.dataset.errorNotificationReady = "false";

    void listenExecutionEvents((event) => {
      if (event.type !== "errorOccurred") return;
      const fields = getErrorFields(event);
      const meta = resolveErrorMeta(fields.code, fields.message, fields.failureCode, fields.resetAt);
      const id = `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
      const nextNotification = {
        id,
        module: fields.module,
        code: fields.code,
        message: meta.message,
        fullMessage: fullErrorMessage(fields.message) || meta.message,
        recovery: meta.recovery,
      };

      // One fact, one toast. Several subsystems can report the same failure
      // for a single user action -- a stale credential is found again by every
      // path that touches it -- and pushing one toast per report stacks
      // identical cards the user has to dismiss one by one. A repeat refreshes
      // the existing card's dismiss timer instead, so the tray keeps saying it
      // for as long as it keeps happening without ever saying it twice.
      const existing = notificationsRef.current.find(
        (notification) => notification.code === fields.code && notification.module === fields.module,
      );
      if (existing) {
        const previous = timers.current.get(existing.id);
        if (previous) clearTimeout(previous);
        timers.current.set(existing.id, setTimeout(() => dismiss(existing.id), DISMISS_AFTER_MS));
        return;
      }

      notificationsRef.current = [nextNotification, ...notificationsRef.current];
      setNotifications(notificationsRef.current);
      const timer = setTimeout(() => dismiss(id), DISMISS_AFTER_MS);
      timers.current.set(id, timer);
    }).then((nextUnlisten) => {
      if (!active) {
        nextUnlisten();
        return;
      }
      unlisten = nextUnlisten;
      document.body.dataset.errorNotificationReady = "true";
      window.dispatchEvent(new Event(READY_EVENT));
    });

    return () => {
      active = false;
      unlisten?.();
      document.body.dataset.errorNotificationReady = "false";
      for (const timer of timers.current.values()) clearTimeout(timer);
      timers.current.clear();
      notificationsRef.current = [];
    };
  }, []);

  function dismiss(id: string) {
    const timer = timers.current.get(id);
    if (timer) clearTimeout(timer);
    timers.current.delete(id);
    notificationsRef.current = notificationsRef.current.filter((notification) => notification.id !== id);
    setNotifications(notificationsRef.current);
  }

  if (notifications.length === 0) return null;

  return (
    <div
      data-error-tray
      role="status"
      aria-live="polite"
      className="fixed bottom-4 right-4 z-[90] flex w-[360px] max-w-[calc(100vw-32px)] flex-col gap-2"
    >
      {notifications.map((notification) => (
        <div
          key={notification.id}
          data-error-toast
          data-error-code={notification.code}
          data-error-module={notification.module}
          data-auto-dismiss-ms={DISMISS_AFTER_MS}
          role="alert"
          className="overflow-hidden rounded-panel border border-[rgba(217,85,85,0.38)] bg-[rgba(22,22,25,0.94)] text-[var(--text-primary)] shadow-[0_16px_38px_rgba(0,0,0,0.45)] backdrop-blur-[20px]"
        >
          <div className="flex items-start gap-3 px-3.5 py-3">
            <span className="mono mt-0.5 rounded-control bg-[rgba(217,85,85,0.16)] px-1.5 py-0.5 text-label font-semibold tracking-[0.6px] text-[var(--status-red)]">
              ERR
            </span>
            <div className="min-w-0 flex-1">
              <div title={notification.fullMessage} className="text-body font-semibold leading-[1.35]">
                {notification.message}
              </div>
              {notification.recovery && (
                <div className="mt-1 text-ui leading-[1.4] text-[var(--text-secondary)]">{notification.recovery}</div>
              )}
              <div className="mono mt-2 truncate text-label text-[var(--text-muted)]">
                {notification.module} · {notification.code}
              </div>
            </div>
            <button
              data-error-dismiss
              title="Dismiss"
              aria-label="Dismiss error"
              onClick={() => dismiss(notification.id)}
              className="flex h-7 w-7 shrink-0 items-center justify-center rounded-panel border border-transparent text-[var(--text-secondary)] transition hover:border-[rgba(217,85,85,0.32)] hover:text-[var(--status-red)]"
            >
              <X size={14} />
            </button>
          </div>
          <div className="h-[3px] origin-left animate-[error-toast-drain_8s_linear_forwards] bg-[var(--status-red)]" />
        </div>
      ))}
    </div>
  );
}
