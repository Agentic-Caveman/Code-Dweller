import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  closestInteractive,
  helpTextForElement,
  positionTooltip,
  TOOLTIP_HOVER_DELAY_MS,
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
  const hoveredRef = useRef<HTMLElement | null>(null);
  const ignoredRef = useRef<HTMLElement | null>(null);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [activeHelp, setActiveHelp] = useState<ActiveHelp | null>(null);
  const [position, setPosition] = useState<TooltipPosition | null>(null);

  useEffect(() => {
    if (!helpMode) {
      setActiveHelp(null);
      return undefined;
    }

    const cancelPending = () => {
      if (timerRef.current !== null) clearTimeout(timerRef.current);
      timerRef.current = null;
    };
    const dismiss = () => {
      cancelPending();
      setActiveHelp(null);
    };
    const onMouseOver = (event: MouseEvent) => {
      const element = closestInteractive(event.target);
      if (element === hoveredRef.current) return;
      hoveredRef.current = element;
      ignoredRef.current = null;
      dismiss();
      if (!element) return;
      const text = helpTextForElement(element);
      if (!text) return;
      timerRef.current = setTimeout(() => {
        timerRef.current = null;
        if (element.isConnected && hoveredRef.current === element && ignoredRef.current !== element) {
          setActiveHelp({ element, text });
        }
      }, TOOLTIP_HOVER_DELAY_MS);
    };
    const onMouseOut = (event: MouseEvent) => {
      const element = hoveredRef.current;
      if (!element) return;
      if (!(event.target instanceof Node) || !element.contains(event.target)) return;
      if (event.relatedTarget instanceof Node && element.contains(event.relatedTarget)) return;
      hoveredRef.current = null;
      ignoredRef.current = null;
      dismiss();
    };
    const onMouseMove = (event: MouseEvent) => {
      if (!hoveredRef.current && event.target instanceof Node) {
        setActiveHelp((current) => current && !current.element.contains(event.target as Node) ? null : current);
      }
    };
    const onFocusIn = (event: FocusEvent) => {
      const element = closestInteractive(event.target);
      if (!element || hoveredRef.current === element || !element.matches(":focus-visible")) return;
      const text = helpTextForElement(element);
      if (text) setActiveHelp({ element, text });
    };
    const onFocusOut = () => {
      setActiveHelp(null);
    };
    const onPointerDown = () => {
      ignoredRef.current = hoveredRef.current;
      dismiss();
    };
    const onScroll = () => {
      ignoredRef.current = hoveredRef.current;
      dismiss();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        ignoredRef.current = hoveredRef.current;
        dismiss();
      }
    };

    document.addEventListener("mouseover", onMouseOver, true);
    document.addEventListener("mousemove", onMouseMove, true);
    document.addEventListener("focusin", onFocusIn, true);
    document.addEventListener("mouseout", onMouseOut, true);
    document.addEventListener("focusout", onFocusOut, true);
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("scroll", onScroll, true);
    document.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("blur", dismiss);
    return () => {
      document.removeEventListener("mouseover", onMouseOver, true);
      document.removeEventListener("mousemove", onMouseMove, true);
      document.removeEventListener("focusin", onFocusIn, true);
      document.removeEventListener("mouseout", onMouseOut, true);
      document.removeEventListener("focusout", onFocusOut, true);
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("scroll", onScroll, true);
      document.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("blur", dismiss);
      cancelPending();
      hoveredRef.current = null;
      ignoredRef.current = null;
    };
  }, [helpMode]);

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

  return createPortal(
    <div
      ref={tooltipRef}
      role="tooltip"
      data-help-tooltip="true"
      data-placement={position?.placement ?? "top"}
      data-help-text={activeHelp.text}
      className="pointer-events-none fixed z-[1500] max-w-[280px] rounded-panel border border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(17,17,20,0.96)] px-3 py-2 text-ui font-semibold leading-5 text-[var(--text-primary)] shadow-[0_14px_38px_rgba(0,0,0,0.42)] backdrop-blur-[18px]"
      style={{
        left: position?.left ?? -9999,
        top: position?.top ?? -9999,
      }}
    >
      {activeHelp.text}
    </div>,
    activeHelp.element.closest("dialog:modal") ?? document.body,
  );
}
