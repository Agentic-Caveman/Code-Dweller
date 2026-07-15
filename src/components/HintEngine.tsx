import { motion } from "framer-motion";
import { X } from "lucide-react";
import { useEffect, useState } from "react";
import { ensureHintEngineSubscription, useSessionUiStore, type ActiveHint } from "../stores/sessionUiStore";

const AUTO_DISMISS_MS = 8000;

interface TargetRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

function targetRect(activeHint: ActiveHint | null): TargetRect | null {
  if (!activeHint) return null;
  const target = document.querySelector<HTMLElement>(activeHint.targetSelector);
  if (!target) return null;
  const rect = target.getBoundingClientRect();
  return {
    left: Math.max(8, rect.left - 8),
    top: Math.max(8, rect.top - 8),
    width: Math.max(36, rect.width + 16),
    height: Math.max(28, rect.height + 16),
  };
}

export function HintEngine() {
  const activeHint = useSessionUiStore((state) => state.activeHint);
  const initialize = useSessionUiStore((state) => state.initializeHints);
  const dismissActive = useSessionUiStore((state) => state.dismissActiveHint);
  const disableAll = useSessionUiStore((state) => state.disableAllHints);
  const [rect, setRect] = useState<TargetRect | null>(null);

  useEffect(() => {
    ensureHintEngineSubscription();
    void initialize().catch(() => undefined);
  }, [initialize]);

  useEffect(() => {
    if (!activeHint) {
      setRect(null);
      return undefined;
    }
    const update = () => setRect(targetRect(activeHint));
    update();
    // TEMPORARY: disabled for CPU profiling
    // const id = window.setInterval(update, 250);
    window.addEventListener("resize", update);
    window.addEventListener("scroll", update, true);
    return () => {
      // window.clearInterval(id);
      window.removeEventListener("resize", update);
      window.removeEventListener("scroll", update, true);
    };
  }, [activeHint]);

  useEffect(() => {
    if (!activeHint) return undefined;
    const timeout = window.setTimeout(() => {
      void dismissActive("auto").catch(() => undefined);
    }, AUTO_DISMISS_MS);
    return () => window.clearTimeout(timeout);
  }, [activeHint, dismissActive]);

  if (!activeHint) return null;

  return (
    <>
      <div
        data-hint-dim="true"
        data-background-nonblocking="true"
        className="pointer-events-none fixed inset-0 z-[70] bg-[rgba(9,9,11,0.18)]"
      />
      {rect && (
        <motion.div
          data-hint-highlight="true"
          data-hint-id={activeHint.id}
          data-hint-target-selector={activeHint.targetSelector}
          className="pointer-events-none fixed z-[85] rounded-[12px] border border-[rgba(var(--mode-accent-rgb),0.78)] shadow-[0_0_0_2px_rgba(var(--mode-accent-rgb),0.16),0_0_30px_rgba(var(--mode-accent-rgb),0.42)]"
          style={{
            left: rect.left,
            top: rect.top,
            width: rect.width,
            height: rect.height,
          }}
          animate={{ opacity: [0.72, 1, 0.72] }}
          transition={{ duration: 1.8, repeat: Infinity, ease: "easeInOut" }}
        />
      )}
      <motion.aside
        data-hint-card="true"
        data-hint-id={activeHint.id}
        data-hint-source={activeHint.source}
        data-auto-dismiss-ms={AUTO_DISMISS_MS}
        initial={{ y: 18, opacity: 0 }}
        animate={{ y: 0, opacity: 1 }}
        exit={{ y: 18, opacity: 0 }}
        transition={{ duration: 0.18, ease: "easeOut" }}
        className="fixed bottom-5 right-5 z-[90] w-[min(360px,calc(100vw-32px))] rounded-[10px] border border-[rgba(var(--mode-accent-rgb),0.36)] bg-[rgba(20,20,23,0.95)] p-4 shadow-[0_18px_52px_rgba(0,0,0,0.44),0_0_0_1px_rgba(231,229,224,0.09)] backdrop-blur-[22px]"
      >
        <div className="flex items-start gap-3">
          <div className="min-w-0 flex-1">
            <div className="text-[13px] font-semibold text-[var(--text-primary)]">{activeHint.title}</div>
            <div className="mt-2 text-[11.5px] leading-5 text-[var(--text-secondary)]">{activeHint.body}</div>
          </div>
          <button
            type="button"
            title="Dismiss hint"
            data-hint-dismiss
            onClick={() => void dismissActive("manual").catch(() => undefined)}
            className="flex h-7 w-7 shrink-0 items-center justify-center rounded-[7px] border border-transparent text-[var(--text-muted)] transition hover:border-[var(--glass-border)] hover:text-[var(--mode-accent)]"
          >
            <X size={14} />
          </button>
        </div>
        <button
          type="button"
          data-hint-disable-all
          onClick={() => void disableAll().catch(() => undefined)}
          className="mt-3 border-0 bg-transparent p-0 text-[11px] font-semibold text-[var(--accent-gold)] hover:text-[var(--text-primary)]"
        >
          Don&apos;t show hints
        </button>
      </motion.aside>
    </>
  );
}
