import { describe, expect, it } from "vitest";
import { shouldDismissSessionsDrawerPointer } from "./sessionDrawerDismiss";

describe("sessions drawer outside-pointer dismissal", () => {
  const inside = { closest: () => null } as unknown as Element;
  const outside = { closest: () => null } as unknown as Element;
  const chatButton = {
    closest: (selector: string) => selector === "[data-chat-drawer-toggle]" ? {} : null,
  } as unknown as Element;
  const drawer = {
    contains: (target: Element) => target === inside,
  } as unknown as Element;

  it("keeps the drawer open when interacting inside it", () => {
    expect(shouldDismissSessionsDrawerPointer(inside, drawer)).toBe(false);
  });

  it("dismisses the drawer for a pointer outside it", () => {
    expect(shouldDismissSessionsDrawerPointer(outside, drawer)).toBe(true);
  });

  it("lets the Chat rail button handle its own toggle instead of closing then reopening", () => {
    expect(shouldDismissSessionsDrawerPointer(chatButton, drawer)).toBe(false);
  });

  it("does not dismiss before the drawer ref has mounted", () => {
    expect(shouldDismissSessionsDrawerPointer(outside, null)).toBe(false);
  });
});
