import { useEffect, useState } from "react";
import { Shield } from "lucide-react";
import { autonomousGetPreApproval, autonomousSetPreApproval, type PermissionDefinition } from "../ipc/permissions";

export function AutonomousPreApprovalPanel() {
  const [preApprovable, setPreApprovable] = useState<PermissionDefinition[]>([]);
  const [preApproved, setPreApproved] = useState<Set<string>>(new Set());
  const [loaded, setLoaded] = useState(false);

  useEffect(() => {
    let active = true;
    const id = setTimeout(() => {
      void autonomousGetPreApproval().then((state) => {
        if (!active) return;
        setPreApprovable(state.preApprovable);
        setPreApproved(new Set(state.preApproved));
        setLoaded(true);
      });
    }, 0);
    return () => {
      clearTimeout(id);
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
    <div data-autonomous-preapproval-panel="true" className="mt-3 rounded-surface border border-[rgba(79,157,217,0.22)] bg-[rgba(79,157,217,0.05)] p-3">
      <div className="mb-3 flex items-center gap-2">
        <Shield size={13} className="text-[var(--accent-blue)]" />
        <span className="mono text-meta font-semibold uppercase tracking-[1.3px] text-[var(--accent-blue)]">Autonomous Pre-Approval</span>
      </div>
      <div className="grid grid-cols-2 gap-2">
        {preApprovable.map((permission) => (
          <label key={permission.key} title={permission.description} className="flex items-center gap-2 rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.42)] px-3 py-2 text-body font-semibold text-[var(--text-primary)]">
            <input
              type="checkbox"
              data-preapproval-toggle={permission.key}
              checked={preApproved.has(permission.key)}
              onChange={() => void toggle(permission.key)}
              className="h-4 w-4 accent-[var(--accent-blue)]"
            />
            <span>{permission.label}</span>
          </label>
        ))}
      </div>
    </div>
  );
}
