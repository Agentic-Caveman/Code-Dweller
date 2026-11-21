const INTERACTIVE_SELECTOR = [
  "button",
  "input",
  "textarea",
  "select",
  "a[href]",
  "[role='button']",
  "[role='menuitem']",
  "[tabindex]:not([tabindex='-1'])",
].join(",");

export const TOOLTIP_HOVER_DELAY_MS = 600;
// Help mode can still read a title while the shared layer suppresses the native popup.
export const suppressedTooltipTitles = new Map<HTMLElement, string>();

export interface HelpAuditResult {
  total: number;
  covered: number;
  missing: string[];
}

export interface TooltipPosition {
  left: number;
  top: number;
  placement: "top" | "bottom" | "left" | "right";
}

export function closestInteractive(target: EventTarget | null): HTMLElement | null {
  if (!(target instanceof Element)) return null;
  return target.closest<HTMLElement>(INTERACTIVE_SELECTOR);
}

export function isVisibleElement(element: HTMLElement): boolean {
  const style = window.getComputedStyle(element);
  return (
    style.display !== "none" &&
    style.visibility !== "hidden" &&
    Number(style.opacity || "1") > 0 &&
    element.getClientRects().length > 0 &&
    !element.closest("[aria-hidden='true']")
  );
}

function clean(value: string | null | undefined): string {
  return String(value ?? "").replace(/\s+/g, " ").trim();
}

function labelFor(element: HTMLElement): string {
  const explicit =
    clean(element.getAttribute("data-help")) ||
    clean(element.getAttribute("aria-label")) ||
    clean(element.getAttribute("title") ?? suppressedTooltipTitles.get(element)) ||
    clean(element.getAttribute("placeholder"));
  if (explicit) return explicit;

  if (element.id) {
    const label = document.querySelector<HTMLLabelElement>(`label[for='${CSS.escape(element.id)}']`);
    const text = clean(label?.textContent);
    if (text) return text;
  }

  const closestLabel = element.closest("label");
  const labelText = clean(closestLabel?.textContent);
  if (labelText) return labelText;

  const text = clean(element.textContent);
  if (text) return text;

  const dataName =
    element.getAttribute("data-composer-toggle") ||
    element.getAttribute("data-panel-header-button") ||
    element.getAttribute("data-model-control-tab") ||
    element.getAttribute("data-settings-toggle") ||
    element.getAttribute("data-session-row") ||
    element.getAttribute("data-task-archive-button") ||
    element.getAttribute("data-task-activity-button");
  return clean(dataName);
}

export function helpTextForElement(element: HTMLElement): string | null {
  const direct = clean(element.getAttribute("data-help"));
  if (direct) return direct;
  const label = labelFor(element);
  if (!label) return null;
  if (label.length > 96) return label.slice(0, 93).trimEnd() + "...";
  return `Use this control for ${label}.`;
}

export function interactiveElements(root: ParentNode = document): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(INTERACTIVE_SELECTOR)).filter(isVisibleElement);
}

export function selectorForElement(element: HTMLElement): string {
  if (element.id) return `#${element.id}`;
  for (const attribute of Array.from(element.attributes)) {
    if (attribute.name.startsWith("data-") && attribute.value) {
      return `${element.tagName.toLowerCase()}[${attribute.name}='${attribute.value}']`;
    }
  }
  const title = clean(element.getAttribute("title") || element.getAttribute("aria-label") || element.textContent);
  return `${element.tagName.toLowerCase()}${title ? `:${title.slice(0, 48)}` : ""}`;
}

export function collectHelpAudit(root: ParentNode = document): HelpAuditResult {
  const elements = interactiveElements(root);
  const missing = elements
    .filter((element) => !helpTextForElement(element))
    .map(selectorForElement);
  return {
    total: elements.length,
    covered: elements.length - missing.length,
    missing,
  };
}

export function positionTooltip(rect: DOMRect, tooltipWidth: number, tooltipHeight: number): TooltipPosition {
  const margin = 8;
  const gap = 14;
  const viewportWidth = window.innerWidth || 1;
  const viewportHeight = window.innerHeight || 1;
  const centeredTop = Math.min(
    Math.max(margin, rect.top + rect.height / 2 - tooltipHeight / 2),
    Math.max(margin, viewportHeight - tooltipHeight - margin),
  );
  const rightCandidate = rect.right + gap;
  if (rightCandidate + tooltipWidth <= viewportWidth - margin) {
    return { left: rightCandidate, top: centeredTop, placement: "right" };
  }
  const leftCandidate = rect.left - tooltipWidth - gap;
  if (leftCandidate >= margin) {
    return { left: leftCandidate, top: centeredTop, placement: "left" };
  }
  const left = Math.min(
    Math.max(margin, rect.left + rect.width / 2 - tooltipWidth / 2),
    Math.max(margin, viewportWidth - tooltipWidth - margin),
  );
  const topCandidate = rect.top - tooltipHeight - gap;
  if (topCandidate >= margin) {
    return { left, top: topCandidate, placement: "top" };
  }
  const bottomCandidate = Math.min(rect.bottom + gap, viewportHeight - tooltipHeight - margin);
  return { left, top: Math.max(margin, bottomCandidate), placement: "bottom" };
}
