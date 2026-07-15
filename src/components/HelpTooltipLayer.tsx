import { useEffect, useRef, useState } from "react";
import {
  closestInteractive,
  helpTextForElement,
  positionTooltip,
  type TooltipPosition,
} from "../help/helpSystem";
import { useSessionUiStore } from "../stores/sessionUiStore";

interface ActiveHelp {
  element: HTMLElement;
  text: string;
}

export function HelpTooltipLayer() {
  const helpMode = useSessionUiStore((state) => state.helpMode);
  const tooltipRef = useRef<HTMLDivElement | null>(null);
  const [activeHelp, setActiveHelp] = useState<ActiveHelp | null>(null);
  const [position, setPosition] = useState<TooltipPosition | null>(null);

  useEffect(() => {
    if (!helpMode) {
      setActiveHelp(null);
      return undefined;
    }

    const activate = (target: EventTarget | null) => {
      const element = closestInteractive(target);
      if (!element) return;
      const text = helpTextForElement(element);
      if (!text) return;
      setActiveHelp({ element, text });
    };

    const deactivate = (event: Event) => {
      const relatedTarget = "relatedTarget" in event ? (event as MouseEvent).relatedTarget : null;
      if (activeHelp?.element && relatedTarget instanceof Node && activeHelp.element.contains(relatedTarget)) return;
      setActiveHelp(null);
    };

    const onMouseOver = (event: MouseEvent) => activate(event.target);
    const onFocusIn = (event: FocusEvent) => activate(event.target);

    document.addEventListener("mouseover", onMouseOver, true);
    document.addEventListener("focusin", onFocusIn, true);
    document.addEventListener("mouseout", deactivate, true);
    document.addEventListener("focusout", deactivate, true);
    return () => {
      document.removeEventListener("mouseover", onMouseOver, true);
      document.removeEventListener("focusin", onFocusIn, true);
      document.removeEventListener("mouseout", deactivate, true);
      document.removeEventListener("focusout", deactivate, true);
    };
  }, [activeHelp?.element, helpMode]);

  useEffect(() => {
    if (!activeHelp) {
      setPosition(null);
      return undefined;
    }

    const update = () => {
      const rect = activeHelp.element.getBoundingClientRect();
      const width = Math.min(280, Math.max(180, tooltipRef.current?.offsetWidth ?? 260));
      const height = tooltipRef.current?.offsetHeight ?? 72;
      setPosition(positionTooltip(rect, width, height));
    };
    update();
    const frame = window.requestAnimationFrame(update);
    window.addEventListener("resize", update);
    window.addEventListener("scroll", update, true);
    return () => {
      window.cancelAnimationFrame(frame);
      window.removeEventListener("resize", update);
      window.removeEventListener("scroll", update, true);
    };
  }, [activeHelp]);

  if (!helpMode || !activeHelp) return null;

  return (
    <div
      ref={tooltipRef}
      data-help-tooltip="true"
      data-placement={position?.placement ?? "top"}
      data-help-text={activeHelp.text}
      className="pointer-events-none fixed z-[135] max-w-[280px] rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(17,17,20,0.96)] px-3 py-2 text-[11.5px] font-semibold leading-5 text-[var(--text-primary)] shadow-[0_14px_38px_rgba(0,0,0,0.42)] backdrop-blur-[18px]"
      style={{
        left: position?.left ?? -9999,
        top: position?.top ?? -9999,
      }}
    >
      {activeHelp.text}
    </div>
  );
}
