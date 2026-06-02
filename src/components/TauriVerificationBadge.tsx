import { useEffect, useState } from "react";
import { CheckCircle2, CircleAlert } from "lucide-react";
import { ping, pingFailForVerification, type CommandError } from "../ipc/commands";

type VerificationState = {
  chunk: string;
  command: string;
  result: "pong";
  typedErrorCode?: string;
  invokedVia: string;
  dataRoot: string;
  timestamp: string;
};

type BadgeState =
  | { status: "checking"; label: string; detail: string }
  | { status: "ok"; label: string; detail: string; state?: VerificationState }
  | { status: "error"; label: string; detail: string };

async function readBrowserVerificationState(): Promise<VerificationState | null> {
  const response = await fetch("/__codedweller/verification-state", {
    cache: "no-store",
  });
  if (!response.ok) return null;
  return (await response.json()) as VerificationState;
}

function formatCommandError(error: unknown): string {
  const maybe = error as Partial<CommandError> | undefined;
  if (maybe?.code && maybe?.message) return `${maybe.code}: ${maybe.message}`;
  return error instanceof Error ? error.message : String(error);
}

export function TauriVerificationBadge() {
  const [badge, setBadge] = useState<BadgeState>({
    status: "checking",
    label: "IPC checking",
    detail: "waiting for Tauri command",
  });

  useEffect(() => {
    let cancelled = false;

    async function verify() {
      try {
        const result = await ping();
        try {
          await pingFailForVerification();
        } catch (error) {
          const detail = formatCommandError(error);
          if (!cancelled) {
            setBadge({
              status: "ok",
              label: `IPC ${result}`,
              detail: detail.includes("PING_FAILED") ? "typed error verified" : detail,
            });
          }
          return;
        }

        if (!cancelled) {
          setBadge({
            status: "error",
            label: "IPC error",
            detail: "typed failure command unexpectedly resolved",
          });
        }
      } catch {
        const state = await readBrowserVerificationState();
        if (!cancelled && state?.result === "pong") {
          setBadge({
            status: "ok",
            label: `IPC ${state.result}`,
            detail: state.typedErrorCode
              ? `${state.invokedVia} · ${state.typedErrorCode} · ${state.dataRoot}`
              : `${state.invokedVia} · ${state.dataRoot}`,
            state,
          });
        } else if (!cancelled) {
          setBadge({
            status: "error",
            label: "IPC unavailable",
            detail: "no recent Tauri verification state",
          });
        }
      }
    }

    void verify();
    return () => {
      cancelled = true;
    };
  }, []);

  const Icon = badge.status === "ok" ? CheckCircle2 : CircleAlert;

  return (
    <div
      data-testid="ipc-ping-status"
      data-status={badge.status}
      data-result={badge.status === "ok" ? "pong" : ""}
      data-verification-timestamp={badge.status === "ok" && "state" in badge ? badge.state?.timestamp ?? "" : ""}
      className="pointer-events-none absolute bottom-3 right-3 z-50 flex max-w-[360px] items-center gap-2 rounded-[8px] border border-[var(--glass-border-hi)] bg-[rgba(8,14,24,0.72)] px-3 py-2 text-[11px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.28)] backdrop-blur-[20px]"
      title={badge.detail}
    >
      <Icon
        size={14}
        aria-hidden
        className={badge.status === "ok" ? "text-[var(--status-green)]" : "text-[var(--status-amber)]"}
      />
      <span className="text-[var(--text-primary)]">{badge.label}</span>
      <span className="mono truncate text-[10px]">{badge.detail}</span>
    </div>
  );
}
