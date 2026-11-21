import { useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { cx as cxShared } from "../../lib/cn";
import { Lock, Shield } from "lucide-react";
import { StatusDot } from "../ui/StatusDot";
import { toneAlpha, type Tone } from "../ui/tones";
import { useDismissableMenu } from "../../lib/useDismissableMenu";
import { fafoWarningText } from "../../lib/fafoWarning";
import { releaseOverlayFocus } from "../../lib/overlayFocus";
import {
  autonomousSnapshotForSession,
  deriveMode,
  useAutonomousModeStore,
  useAutonomousSnapshot,
  type PermissionMode,
} from "../../stores/autonomousModeStore";
import { useChatHistoryStoreForSurface } from "../../stores/chatHistoryContext";
import { usePreferencesStore } from "../../stores/preferencesStore";
import { usePermissionStore } from "../../stores/permissionStore";
import {
  useWorkerAuthority,
  type WorkerAuthority,
} from "../../stores/workerAuthorityContext";
import { listenExecutionEvents } from "../../ipc/executionStream";

const MODE_LABELS: Record<PermissionMode, string> = {
  ask: "Ask Permission",
  autonomous: "Autonomous",
  fafo: "FAFO",
};

const MODE_DESCRIPTIONS: Record<PermissionMode, string> = {
  ask: "prompts before each action",
  autonomous: "pre-approved actions run",
  fafo: "no prompts for ordinary actions",
};

const MODE_TONES: Record<PermissionMode, Tone> = {
  ask: "green",
  autonomous: "amber",
  fafo: "red",
};

/// What the inherited (worker-surface) chip displays for the parent snapshot it
/// holds. Pure so the authority contract is directly testable: the chip must
/// derive the SAME effective posture the backend's `effective_mode` mapping
/// derives from the parent session's flags.
export function inheritedPermissionPresentation(
  snapshot: { enabled: boolean; paused: boolean; fafo: boolean } | null,
): {
  mode: PermissionMode;
  label: string;
  description: string;
  tone: Tone;
} {
  const mode = deriveMode(snapshot);
  return {
    mode,
    label: MODE_LABELS[mode],
    description: MODE_DESCRIPTIONS[mode],
    tone: MODE_TONES[mode],
  };
}

/// The composer permission pill.
///
/// Two authorities, honestly separated:
///  * On an ordinary chat surface the session owns its mode and the pill edits it.
///  * On a delegated-run (subagent) surface the pill is READ-ONLY and shows the
///    PARENT session's effective posture — the one `agent_runs::run_turn`
///    derives per turn and stamps into the run's tool metadata. Displaying the
///    run session's own (never-configured) state used to show "Ask Permission"
///    while the worker executed Autonomous.
const EMPTY_SESSION_STANDING: never[] = [];

export function presentedSessionPermissionMode(
  sessionId: string | null,
  snapshot: { enabled: boolean; paused: boolean; fafo: boolean } | null,
  defaultMode: PermissionMode | null | undefined,
): PermissionMode {
  return sessionId ? deriveMode(snapshot) : defaultMode ?? "ask";
}

export function PermissionsChip({ compact = false }: { compact?: boolean }) {
  const worker = useWorkerAuthority();
  return worker ? (
    <InheritedPermissionsChip compact={compact} worker={worker} />
  ) : (
    <SessionPermissionsChip compact={compact} />
  );
}

function InheritedPermissionsChip({
  compact,
  worker,
}: {
  compact: boolean;
  worker: WorkerAuthority;
}) {
  const snapshot = useAutonomousModeStore((store) =>
    autonomousSnapshotForSession(store, worker.parentSessionId),
  );
  const load = useAutonomousModeStore((store) => store.load);
  const [isOpen, setIsOpen] = useState(false);
  const presentation = inheritedPermissionPresentation(snapshot);
  const menuRef = useDismissableMenu<HTMLDivElement>(isOpen, () => setIsOpen(false));

  useEffect(() => {
    void load(worker.parentSessionId);
  }, [load, worker.parentSessionId]);

  // The posture is inherited LIVE: when the parent chat's mode changes, the
  // backend emits `autonomousStateChanged` naming the parent session, and the
  // next worker turn derives the new posture. The worker pane must show that
  // authority, not a snapshot from when the pane opened.
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    void listenExecutionEvents((event) => {
      if (event.type !== "autonomousStateChanged") return;
      if (event.sessionId !== worker.parentSessionId) return;
      void load(worker.parentSessionId);
    })
      .then((stop) => {
        if (cancelled) stop();
        else unlisten = stop;
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [load, worker.parentSessionId]);

  return (
    <div className="relative" ref={menuRef}>
      <button
        type="button"
        data-permissions-chip="true"
        data-permissions-inherited="true"
        data-permission-mode={presentation.mode}
        aria-expanded={isOpen}
        aria-haspopup="menu"
        title="Permission mode — inherited from the parent chat (read-only)"
        onClick={() => setIsOpen((value) => !value)}
        className={cnChip(compact)}
      >
        <Shield size={14} className="text-[var(--text-secondary)]" />
        <span className="flex gap-1">
          <StatusDot tone="green" size={6} dim={presentation.mode !== "ask"} />
          <StatusDot tone="amber" size={6} dim={presentation.mode !== "autonomous"} />
          <StatusDot tone="red" size={6} dim={presentation.mode !== "fafo"} />
        </span>
        {!compact && <Lock size={11} className="text-[var(--text-muted)]" />}
      </button>
      {isOpen && (
        <div
          role="menu"
          data-permissions-inherited-menu="true"
          className="absolute bottom-[calc(100%+8px)] left-0 z-50 w-[324px] overflow-hidden rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.92)] p-3 shadow-[0_18px_46px_rgba(0,0,0,0.48)] backdrop-blur-[28px]"
        >
          <div className="mono mb-2 flex items-center gap-1.5 text-label font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">
            <Lock size={11} /> Inherited permission mode
          </div>
          <div className="mb-2 flex items-center gap-2">
            <StatusDot tone={presentation.tone} size={7} />
            <span className="text-body font-extrabold text-[var(--text-primary)]">
              {presentation.label}
            </span>
            <span className="mono text-micro tracking-[0.4px] text-[var(--text-secondary)]">
              {presentation.description}
            </span>
          </div>
          <p className="m-0 text-body leading-[1.5] text-[var(--text-secondary)]">
            {worker.runLabel} executes with the parent chat's permission mode,
            derived fresh on every turn. It is shown read-only here — change it
            in the parent chat.
          </p>
        </div>
      )}
    </div>
  );
}

function SessionPermissionsChip({ compact = false }: { compact?: boolean }) {
  const chatStore = useChatHistoryStoreForSurface();
  const permissionSessionId = chatStore(
    (state) => (state.incognito ? null : state.sessionId) ?? state.incognitoSessionId,
  );
  const ensureSession = chatStore((state) => state.ensureSession);
  const snapshot = useAutonomousSnapshot();
  const load = useAutonomousModeStore((store) => store.load);
  const setMode = useAutonomousModeStore((store) => store.setMode);
  const setFafo = useAutonomousModeStore((store) => store.setFafo);
  // This chip belongs to one surface, so it reads that session's standing
  // grants rather than a shared list the last surface to initialise had won.
  const sessionStanding = usePermissionStore(
    (store) => store.sessionStandingBySession[permissionSessionId ?? ""] ?? EMPTY_SESSION_STANDING,
  );
  const initializePermissions = usePermissionStore((store) => store.initialize);
  const revokeSessionStanding = usePermissionStore((store) => store.revokeSessionStanding);
  const agentName = usePreferencesStore((store) => store.preferences?.agentName)?.trim() || "The agent";
  const defaultPermissionMode = usePreferencesStore((store) => store.preferences?.defaultPermissionMode);
  const [isOpen, setIsOpen] = useState(false);
  const [confirmFafo, setConfirmFafo] = useState(false);
  // Before the first project is chosen, the session has not been created.
  // Show the actual new-session default rather than the unrelated unscoped
  // runtime's Ask posture. Once a session exists, its own state is authoritative.
  const mode = presentedSessionPermissionMode(permissionSessionId, snapshot, defaultPermissionMode);
  const menuRef = useDismissableMenu<HTMLDivElement>(isOpen, () => setIsOpen(false));

  useEffect(() => {
    void load(permissionSessionId);
    void initializePermissions(permissionSessionId).catch(() => undefined);
  }, [initializePermissions, load, permissionSessionId]);

  const options = [
    { mode: "ask" as const, label: "Ask Permission", description: "prompt before each action", tone: "green" },
    { mode: "autonomous" as const, label: "Autonomous", description: "pre-approved actions run", tone: "amber" },
    { mode: "fafo" as const, label: "FAFO", description: "no prompts for ordinary actions", tone: "red" },
  ];

  const permissionOwner = () => permissionSessionId ? Promise.resolve(permissionSessionId) : ensureSession();

  const choose = (next: PermissionMode) => {
    setIsOpen(false);
    if (next === "fafo") {
      // FAFO always requires the same explicit confirmation as Settings.
      if (mode !== "fafo") setConfirmFafo(true);
      return;
    }
    // Editing the mode before project selection creates the durable session
    // first; updating the unscoped runtime would lose the user's choice.
    void permissionOwner().then((sessionId) => setMode(next, sessionId));
  };

  return (
    <div className="relative" ref={menuRef}>
      <button
        type="button"
        data-permissions-chip="true"
        data-permission-mode={mode}
        aria-expanded={isOpen}
        aria-haspopup="menu"
        title="Permission mode"
        onClick={() => setIsOpen((value) => !value)}
        className={cnChip(compact)}
      >
        <Shield size={14} className="text-[var(--text-secondary)]" />
        <span className="flex gap-1">
          <StatusDot tone="green" size={6} dim={mode !== "ask"} />
          <StatusDot tone="amber" size={6} dim={mode !== "autonomous"} />
          <StatusDot tone="red" size={6} dim={mode !== "fafo"} />
        </span>
      </button>
      {isOpen && (
        <div
          role="menu"
          className="absolute bottom-[calc(100%+8px)] left-0 z-50 w-[324px] overflow-hidden rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_18px_46px_rgba(0,0,0,0.48)] backdrop-blur-[28px]"
        >
          {options.map((option) => {
            const selected = option.mode === mode;
            return (
              <button
                type="button"
                key={option.mode}
                role="menuitemradio"
                aria-checked={selected}
                data-permission-option={option.mode}
                onClick={() => choose(option.mode)}
                className={cn(
                  "flex w-full items-center gap-3 rounded-surface px-3 py-2.5 text-left transition hover:bg-[rgba(255,255,255,0.04)]",
                  selected && "bg-[rgba(255,255,255,0.045)]",
                )}
              >
                <span
                  className="flex h-7 w-7 shrink-0 items-center justify-center rounded-panel border"
                  style={{
                    borderColor: toneAlpha(option.tone as Tone, selected ? 0.42 : 0.24),
                    background: toneAlpha(option.tone as Tone, selected ? 0.12 : 0.06),
                  }}
                >
                  <StatusDot tone={option.tone as Tone} size={7} />
                </span>
                <span className="min-w-0 flex-1">
                  <span className="block whitespace-nowrap text-body font-extrabold text-[var(--text-primary)]">
                    {option.label}
                  </span>
                  <span className="mono mt-0.5 block whitespace-nowrap text-micro tracking-[0.4px] text-[var(--text-secondary)]">
                    {option.description}
                  </span>
                </span>
              </button>
            );
          })}
          <div className="mx-2 my-1.5 border-t border-[var(--glass-border)]" />
          <div className="px-3 pb-1 pt-1 text-label font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">
            Session grants
          </div>
          {sessionStanding.length === 0 ? (
            <div className="px-3 pb-2 text-ui text-[var(--text-muted)]">No temporary standing grants.</div>
          ) : (
            <div className="flex max-h-[180px] flex-col gap-1 overflow-auto px-1 pb-1">
              {sessionStanding.map((grant) => (
                <div
                  key={grant.grantKey}
                  data-session-standing-grant="true"
                  className="flex items-center gap-2 rounded-surface px-2 py-2"
                >
                  <div className="min-w-0 flex-1">
                    <div className="truncate text-ui font-semibold text-[var(--text-primary)]" title={grant.display.command ?? grant.display.label}>
                      {grant.display.command ?? grant.display.label}
                    </div>
                    {grant.display.command && (
                      <div className="mt-0.5 truncate text-meta text-[var(--text-secondary)]">{grant.display.label}</div>
                    )}
                    {grant.display.cwd && (
                      <div className="mono mt-0.5 truncate text-micro text-[var(--text-muted)]" title={grant.display.cwd}>
                        {grant.display.cwd}
                      </div>
                    )}
                  </div>
                  <button
                    type="button"
                    data-revoke-session-standing="true"
                    onClick={(event) => {
                      event.stopPropagation();
                      if (permissionSessionId) void revokeSessionStanding(grant.grantKey, permissionSessionId);
                    }}
                    className="shrink-0 rounded-control border border-[rgba(217,85,85,0.25)] px-2 py-1 text-meta font-semibold text-[var(--status-red)]"
                  >
                    Revoke
                  </button>
                </div>
              ))}
            </div>
          )}
        </div>
      )}
      {confirmFafo && (
        <FafoConfirmModal
          agentName={agentName}
          onConfirm={() => {
            setConfirmFafo(false);
            void permissionOwner().then((sessionId) => setFafo(true, sessionId));
          }}
          onCancel={() => setConfirmFafo(false)}
        />
      )}
    </div>
  );
}

function cnChip(compact: boolean) {
  return cn(
    "mono flex shrink-0 items-center gap-1.5 rounded-surface border border-transparent bg-transparent py-1.5 text-subhead text-[var(--text-primary)] transition hover:bg-[rgba(255,255,255,0.06)] hover:shadow-[0_0_14px_rgba(255,255,255,0.08)]",
    compact ? "h-7 w-7 justify-center px-1 [&>span]:hidden" : "px-2",
  );
}

const cn = cxShared;

export function FafoConfirmModal({
  agentName,
  onConfirm,
  onCancel,
}: {
  agentName: string;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  const confirmWithoutStealingScroll = () => {
    releaseOverlayFocus("[data-fafo-confirm=\"true\"]");
    onConfirm();
  };
  const cancelWithoutStealingScroll = () => {
    releaseOverlayFocus("[data-fafo-confirm=\"true\"]");
    onCancel();
  };
  // Intentionally no backdrop-click or Escape dismissal: a FAFO opt-in must be
  // an explicit choice (Dance with the Devil / Cancel), never an accidental
  // click-away. Rendered through a portal to document.body so it is centred on
  // the viewport and blurs the whole screen, regardless of any ancestor with a
  // backdrop-filter (e.g. the composer) that would otherwise trap `fixed`.
  return createPortal(
    <div
      className="fixed inset-0 z-[120] flex items-center justify-center bg-[rgba(12,12,14,0.66)] p-4 backdrop-blur-[10px]"
      role="presentation"
    >
      <section
        data-fafo-confirm="true"
        role="dialog"
        aria-labelledby="fafo-confirm-title"
        className="w-full max-w-[520px] rounded-surface border border-[rgba(217,85,85,0.42)] bg-[rgba(20,20,23,0.97)] p-5 shadow-[0_22px_60px_rgba(0,0,0,0.55)] backdrop-blur-[30px]"
      >
        <div className="mb-3 mono text-meta font-semibold uppercase tracking-[1.4px] text-[var(--status-red)]">
          FAFO Mode
        </div>
        <h2
          id="fafo-confirm-title"
          className="m-0 mb-2 text-display font-semibold text-[var(--text-primary)]"
        >
          Let {agentName} run without prompts?
        </h2>
        <p className="mb-5 text-body leading-[1.55] text-[var(--text-secondary)]">
          {fafoWarningText(agentName)}
        </p>
        <div className="flex justify-end gap-2">
          <button
            type="button"
            data-fafo-cancel
            onClick={cancelWithoutStealingScroll}
            className="rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.42)] px-4 py-2 text-body font-semibold text-[var(--text-secondary)]"
          >
            Cancel
          </button>
          <button
            type="button"
            data-fafo-confirm
            onClick={confirmWithoutStealingScroll}
            className="rounded-panel border border-[rgba(217,85,85,0.5)] bg-[rgba(217,85,85,0.12)] px-4 py-2 text-body font-semibold text-[var(--status-red)] hover:bg-[rgba(217,85,85,0.2)]"
          >
            Dance with the Devil
          </button>
        </div>
      </section>
    </div>,
    document.body,
  );
}
