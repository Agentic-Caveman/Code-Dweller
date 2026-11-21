import { useEffect, useState } from "react";
import { integratedShellDistributions, type ContainmentState, type IntegratedShell, type WslDistribution } from "../ipc/containment";
import { Dropdown } from "./ui/Dropdown";
import { describeError } from "../lib/describeError";

export function IntegratedShellSetting({ state, busy, onChange }: {
  state: ContainmentState | null;
  busy: boolean;
  onChange: (shell: IntegratedShell, distribution?: string | null) => void;
}) {
  const shell = state?.integratedShell ?? "flint";
  const distribution = state?.wslDistribution ?? "";
  const [distributions, setDistributions] = useState<WslDistribution[]>([]);
  const [discoveryError, setDiscoveryError] = useState<string | null>(null);
  useEffect(() => {
    if (shell !== "wsl2") return;
    let cancelled = false;
    integratedShellDistributions().then((items) => { if (!cancelled) { setDistributions(items); setDiscoveryError(null); } })
      .catch((error: unknown) => { if (!cancelled) setDiscoveryError(describeError(error)); });
    return () => { cancelled = true; };
  }, [shell]);
  return <div className="mb-4 flex flex-col gap-2" data-integrated-shell-setting>
    <span className="font-semibold text-[var(--text-primary)]">Integrated Shell</span>
    <Dropdown value={shell} disabled={busy || !state}
      className="w-[200px] max-w-full self-start"
      onChange={(selected) => onChange(selected, distribution.trim() || null)}
      options={[{ value: "flint", label: "Flint" }, { value: "powershell", label: "PowerShell" }, { value: "wsl2", label: "WSL2" }]} />
    <p className="text-meta text-[var(--text-muted)]">Controls agent command execution. The visible terminal has its own preference.</p>
    {state?.enabled && <p className="text-meta text-[var(--text-muted)]">Turn off Containment below before selecting PowerShell or WSL2. Switching shells will not disable it automatically.</p>}
    {shell !== "flint" && <p className="text-meta text-[var(--text-muted)]">This shell uses its normal user environment without OS containment. Workspace isolation still selects where work happens.</p>}
    {shell === "wsl2" && <div className="text-meta text-[var(--text-secondary)]">
      <span>WSL2 distribution</span>
      <Dropdown value={distribution} disabled={busy || !distributions.length}
        className="mt-2 w-[280px] max-w-full"
        onChange={(selected) => onChange("wsl2", selected || null)}
        options={[{ value: "", label: `Windows default (${distributions.find((item) => item.isDefault)?.name ?? "unavailable"})`,
          disabled: !distributions.some((item) => item.isDefault && item.suitable) },
          ...distributions.filter((item) => item.suitable).map((item) => ({ value: item.name, label: item.name }))]} />
      {discoveryError && <p role="alert">{discoveryError}</p>}
      <p>Windows’ default is never changed. Docker Desktop’s internal distributions are not development shells.</p>
    </div>}
  </div>;
}
