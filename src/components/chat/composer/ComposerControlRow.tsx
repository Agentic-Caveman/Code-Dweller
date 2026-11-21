import { useEffect, useRef, useState, type ReactNode } from "react";
import { Brain, Folder, Shield } from "lucide-react";
import { modeForWidth, type ComposerControlLayoutMode } from "./composerControlLayout";

export interface ComposerControlRowProps {
  mode?: ComposerControlLayoutMode;
  permission: ReactNode;
  root: ReactNode;
  reasoning: ReactNode;
  model: ReactNode;
  context: ReactNode;
  composer: ReactNode;
}

export function ComposerControlRow({ mode: forcedMode, permission, root, reasoning, model, context, composer }: ComposerControlRowProps) {
  const ref = useRef<HTMLDivElement>(null);
  const [measuredMode, setMeasuredMode] = useState<ComposerControlLayoutMode>("full");
  useEffect(() => {
    if (forcedMode || !ref.current || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(([entry]) => setMeasuredMode(modeForWidth(entry.contentRect.width)));
    observer.observe(ref.current);
    return () => observer.disconnect();
  }, [forcedMode]);
  const mode = forcedMode ?? measuredMode;
  return (
    <div ref={ref} data-composer-control-row={mode} className="w-full min-w-0">
      <div data-composer-inside-controls="true">{composer}</div>
      <div data-composer-external-controls="true" className="flex min-w-0 items-center justify-between gap-1 px-2">
        <div className="flex min-w-0 items-center gap-1">
          <ControlShell mode={mode} icon={<Shield size={12} />} label="Permissions">{permission}</ControlShell>
          <ControlShell mode={mode} icon={<Folder size={12} />} label="Project folder">{root}</ControlShell>
        </div>
        <div className="flex min-w-0 items-center justify-end gap-1">
          <ControlShell mode={mode} icon={<Brain size={12} />} label="Reasoning" dataKey="reasoning-control">{reasoning}</ControlShell>
          <ControlShell mode={mode} icon={<span aria-hidden="true">◉</span>} label="Model" dataKey="model-control">{model}</ControlShell>
          <ControlShell mode={mode} icon={<span aria-hidden="true">◌</span>} label="Context">{context}</ControlShell>
        </div>
      </div>
    </div>
  );
}

function ControlShell({ mode, icon, label, children, dataKey }: { mode: ComposerControlLayoutMode; icon: ReactNode; label: string; children: ReactNode; dataKey?: string }) {
  return (
    <div data-composer-control={dataKey ?? label.toLowerCase().replace(/\s+/g, "-")} title={label} className={mode === "full" ? "min-w-0" : "flex h-7 w-7 items-center justify-center overflow-hidden [&>button]:!px-1 [&>button]:!text-[0px] [&_span]:!hidden"}>
      {mode === "full" ? children : icon}
    </div>
  );
}
