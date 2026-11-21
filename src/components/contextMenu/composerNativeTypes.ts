/** Native WebView2 menu payload. IDs and labels are supplied by WebView2 for
 * the current right-click, including spelling candidates and nested items. */
export interface NativeComposerItem {
  id: number;
  name: string;
  label: string;
  shortcut: string;
  kind: "separator" | "submenu" | "checkbox" | "radio" | "command";
  enabled: boolean;
  checked: boolean;
  children: NativeComposerItem[];
}

/** WebView2 labels include Win32 accelerator hints (Cu&t, &Copy), which the
 * native Windows menu interprets, but React would display literally. */
export function displayNativeMenuLabel(label: string): string {
  return label.replace(/&&|&/g, (match) => match === "&&" ? "&" : "");
}

export interface NativeComposerRequest {
  id: number;
  items: NativeComposerItem[];
}

export function isComposerContextTarget(target: EventTarget | null): boolean {
  const element = target && typeof (target as Element).closest === "function" ? target as Element
    : typeof Node !== "undefined" && target instanceof Node ? target.parentElement : null;
  return Boolean(element?.closest("[data-chat-composer='true']"));
}
