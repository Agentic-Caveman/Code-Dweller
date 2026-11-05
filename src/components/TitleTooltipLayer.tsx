import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useSessionUiStore } from "../stores/sessionUiStore";

type TooltipSource = "pointer" | "focus";

interface ActiveTitleTooltip {
  element: HTMLElement;
  text: string;
  source: TooltipSource;
  pointerX: number;
  pointerY: number;
}

export interface TitleTooltipPosition {
  left: number;
  top: number;
  placement: "top" | "bottom";
}

export function positionTitleTooltip(
  anchorX: number,
  anchorY: number,
  tooltipWidth: number,
  tooltipHeight: number,
  viewportWidth = window.innerWidth || 1,
  viewportHeight = window.innerHeight || 1,
): TitleTooltipPosition {
  const margin = 8;
  const gap = 14;
  const left = Math.min(
    Math.max(margin, anchorX - tooltipWidth / 2),
    Math.max(margin, viewportWidth - tooltipWidth - margin),
  );
  const topCandidate = anchorY - tooltipHeight - gap;
  if (topCandidate >= margin) {
    return { left, top: topCandidate, placement: "top" };
  }
  const bottom = Math.min(
    anchorY + gap,
    Math.max(margin, viewportHeight - tooltipHeight - margin),
  );
  return { left, top: Math.max(margin, bottom), placement: "bottom" };
}

/**
 * Replaces browser-native `title` popups with one app-owned tooltip layer.
 * Native tooltips cannot be positioned by CSS; suppressing the title only
 * while its element is hovered/focused lets Code Dweller keep the existing
 * title attributes as the source of truth while placing the visible tooltip
 * above the pointer.
 */
export function TitleTooltipLayer() {
  const helpMode = useSessionUiStore((state) => state.helpMode);
  const tooltipRef = useRef<HTMLDivElement | null>(null);
  const hoveredRef = useRef<HTMLElement | null>(null);
  const focusedRef = useRef<HTMLElement | null>(null);
  const suppressedTitlesRef = useRef(new Map<HTMLElement, string>());
  const lastPointerRef = useRef({ x: 0, y: 0 });
  const [active, setActive] = useState<ActiveTitleTooltip | null>(null);
  const [position, setPosition] = useState<TitleTooltipPosition | null>(null);

  useEffect(() => {
    const suppressedTitles = suppressedTitlesRef.current;

    const findTooltipElement = (target: EventTarget | null): HTMLElement | null => {
      if (!(target instanceof Element)) return null;
      let element: Element | null = target;
      while (element) {
        if (element instanceof HTMLElement
          && (element.hasAttribute("title") || suppressedTitles.has(element))) {
          return element;
        }
        element = element.parentElement;
      }
      return null;
    };

    const suppressNativeTitle = (element: HTMLElement): string | null => {
      const current = element.getAttribute("title");
      if (current !== null) {
        if (current.trim()) suppressedTitles.set(element, current);
        element.removeAttribute("title");
      }
      const text = suppressedTitles.get(element)?.trim();
      return text || null;
    };

    const restoreTitle = (element: HTMLElement | null) => {
      if (!element || hoveredRef.current === element || focusedRef.current === element) return;
      const title = suppressedTitles.get(element);
      if (title !== undefined && !element.hasAttribute("title")) element.setAttribute("title", title);
      suppressedTitles.delete(element);
    };

    const focusTooltip = (element: HTMLElement, text: string) => {
      if (helpMode) {
        setActive(null);
        return;
      }
      const rect = element.getBoundingClientRect();
      setActive({
        element,
        text,
        source: "focus",
        pointerX: rect.left + rect.width / 2,
        pointerY: rect.top,
      });
    };

    const pointerTooltip = (element: HTMLElement, text: string, x: number, y: number) => {
      if (helpMode) {
        setActive(null);
        return;
      }
      setActive({ element, text, source: "pointer", pointerX: x, pointerY: y });
    };

    const onPointerOver = (event: PointerEvent) => {
      const element = findTooltipElement(event.target);
      if (!element) return;
      const previous = hoveredRef.current;
      hoveredRef.current = element;
      if (previous && previous !== element) restoreTitle(previous);
      const text = suppressNativeTitle(element);
      if (!text) return;
      lastPointerRef.current = { x: event.clientX, y: event.clientY };
      pointerTooltip(element, text, event.clientX, event.clientY);
    };

    const onPointerMove = (event: PointerEvent) => {
      const element = hoveredRef.current;
      if (!element) return;
      const text = suppressNativeTitle(element);
      if (!text) return;
      lastPointerRef.current = { x: event.clientX, y: event.clientY };
      pointerTooltip(element, text, event.clientX, event.clientY);
    };

    const onPointerOut = (event: PointerEvent) => {
      const element = hoveredRef.current;
      if (!element) return;
      const related = event.relatedTarget;
      if (related instanceof Node && element.contains(related)) return;
      hoveredRef.current = null;
      if (focusedRef.current === element) {
        const text = suppressNativeTitle(element);
        if (text) focusTooltip(element, text);
      } else {
        setActive(null);
      }
      restoreTitle(element);
    };

    const onFocusIn = (event: FocusEvent) => {
      const element = findTooltipElement(event.target);
      if (!element) return;
      const previous = focusedRef.current;
      focusedRef.current = element;
      if (previous && previous !== element) restoreTitle(previous);
      const text = suppressNativeTitle(element);
      if (!text || hoveredRef.current === element) return;
      focusTooltip(element, text);
    };

    const onFocusOut = (event: FocusEvent) => {
      const element = focusedRef.current;
      if (!element) return;
      const related = event.relatedTarget;
      if (related instanceof Node && element.contains(related)) return;
      focusedRef.current = null;
      if (hoveredRef.current === element) {
        const text = suppressNativeTitle(element);
        if (text) {
          const { x, y } = lastPointerRef.current;
          pointerTooltip(element, text, x, y);
        }
      } else {
        setActive(null);
      }
      restoreTitle(element);
    };

    document.addEventListener("pointerover", onPointerOver, true);
    document.addEventListener("pointermove", onPointerMove, true);
    document.addEventListener("pointerout", onPointerOut, true);
    document.addEventListener("focusin", onFocusIn, true);
    document.addEventListener("focusout", onFocusOut, true);
    return () => {
      document.removeEventListener("pointerover", onPointerOver, true);
      document.removeEventListener("pointermove", onPointerMove, true);
      document.removeEventListener("pointerout", onPointerOut, true);
      document.removeEventListener("focusin", onFocusIn, true);
      document.removeEventListener("focusout", onFocusOut, true);
      hoveredRef.current = null;
      focusedRef.current = null;
      for (const [element, title] of suppressedTitles) {
        if (!element.hasAttribute("title")) element.setAttribute("title", title);
      }
      suppressedTitles.clear();
    };
  }, [helpMode]);

  useLayoutEffect(() => {
    if (!active) {
      setPosition(null);
      return undefined;
    }

    const update = () => {
      const width = tooltipRef.current?.offsetWidth ?? 160;
      const height = tooltipRef.current?.offsetHeight ?? 28;
      let anchorX = active.pointerX;
      let anchorY = active.pointerY;
      if (active.source === "focus") {
        const rect = active.element.getBoundingClientRect();
        anchorX = rect.left + rect.width / 2;
        anchorY = rect.top;
      }
      setPosition(positionTitleTooltip(anchorX, anchorY, width, height));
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
  }, [active]);

  if (!active || helpMode) return null;

  return createPortal(
    <div
      ref={tooltipRef}
      role="tooltip"
      data-title-tooltip
      data-placement={position?.placement ?? "top"}
      className="pointer-events-none fixed z-[190] max-w-[320px] rounded-control border border-[rgba(255,255,255,0.16)] bg-[rgba(17,17,20,0.98)] px-2 py-1 text-label font-semibold leading-4 text-[var(--text-primary)] shadow-[0_8px_24px_rgba(0,0,0,0.42)]"
      style={{
        left: position?.left ?? -9999,
        top: position?.top ?? -9999,
      }}
    >
      {active.text}
    </div>,
    document.body,
  );
}
