import { useEffect, useState } from "react";
import { Lock, Shield } from "lucide-react";
import { autonomousGetPreApproval, autonomousSetPreApproval } from "../ipc/permissions";

const CLASS_LABELS: Record<string, string> = {
  "action:reversible-local": "Reversible local changes",
  "action:destructive-local": "Destructive local changes",
  "action:network-access": "Network access",
  "action:read-file": "Read files",
  "action:write-file": "Write files",
  "action:host-destructive": "Host-destructive actions",
  "action:security-root-mutation": "Security state changes",
  "action:secret-egress": "Secret egress",
  "action:host-persistence": "Host persistence",
  "action:external-irreversible": "External irreversible actions",
  "action:runtime-bypass": "Runtime bypass",
};

function label(actionClass: string): string {
  return CLASS_LABELS[actionClass] ?? actionClass;
}

export function AutonomousPreApprovalPanel() {
  const [preApprovable, setPreApprovable] = useState<string[]>([]);
  const [hardBoundary, setHardBoundary] = useState<string[]>([]);
  const [preApproved, setPreApproved] = useState<Set<string>>(new Set());
  const [loaded, setLoaded] = useState(false);

  useEffect(() => {
    let active = true;
    void autonomousGetPreApproval().then((state) => {
      if (!active) return;
      setPreApprovable(state.preApprovable);
      setHardBoundary(state.hardBoundary);
      setPreApproved(new Set(state.preApproved));
      setLoaded(true);
    });
    return () => {
      active = false;
    };
  }, []);

  const toggle = async (actionClass: string) => {
    const next = new Set(preApproved);
    if (next.has(actionClass)) next.delete(actionClass);
    else next.add(actionClass);
    setPreApproved(next);
    const result = await autonomousSetPreApproval([...next]);
    setPreApproved(new Set(result.preApproved));
  };

  if (!loaded) return null;

  return (
    <div data-autonomous-preapproval-panel="true" className="mt-3 rounded-[10px] border border-[rgba(58,123,213,0.22)] bg-[rgba(58,123,213,0.05)] p-3">
      <div className="mb-3 flex items-center gap-2">
        <Shield size={13} className="text-[var(--accent-blue)]" />
        <span className="mono text-[10px] font-semibold uppercase tracking-[1.3px] text-[var(--accent-blue)]">Autonomous Pre-Approval</span>
      </div>
      <div className="grid grid-cols-2 gap-2">
        {preApprovable.map((actionClass) => (
          <label key={actionClass} className="flex items-center gap-2 rounded-[8px] border border-[var(--border)] bg-[rgba(20,34,54,0.42)] px-3 py-2 text-[12px] font-semibold text-[var(--text-primary)]">
            <input
              type="checkbox"
              data-preapproval-toggle={actionClass}
              checked={preApproved.has(actionClass)}
              onChange={() => void toggle(actionClass)}
              className="h-4 w-4 accent-[var(--accent-blue)]"
            />
            <span>{label(actionClass)}</span>
          </label>
        ))}
      </div>
      <div className="mt-3 grid grid-cols-2 gap-2">
        {hardBoundary.map((actionClass) => (
          <div key={actionClass} data-hard-boundary-class={actionClass} className="flex items-center gap-2 text-[11px] font-semibold text-[var(--text-muted)]">
            <Lock size={11} />
            <span>{label(actionClass)}</span>
          </div>
        ))}
      </div>
    </div>
  );
}
