import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "../../diagnostics/transitionInstrumentation";
import { ContextMenuRenderer } from "./ContextMenuRenderer";
import { NativeComposerMenu } from "./NativeComposerMenu";
import { isComposerContextTarget, type NativeComposerRequest } from "./composerNativeTypes";
import { contextMenuIntentFromKeyboard, contextMenuIntentFromPointer, contextMenuTargetKey, resolveContextMenuTarget } from "./targets";
import { consumeContextMenuEscape } from "./contextMenuEscape";
import type { ContextMenuOpenOptions, ContextMenuTarget } from "./types";

interface ActiveMenu extends ContextMenuOpenOptions {
  id: number;
  target: ContextMenuTarget;
  targetKey: string;
}

interface ActiveNativeComposer {
  request: NativeComposerRequest;
  x: number;
  y: number;
}

interface ContextMenuApi {
  openContextMenu: (target: ContextMenuTarget, options: ContextMenuOpenOptions) => number;
  closeContextMenu: (id?: number, restoreFocus?: boolean) => void;
}

const ContextMenuContext = createContext<ContextMenuApi | null>(null);

export function useOptionalContextMenu() {
  return useContext(ContextMenuContext);
}

export function useContextMenu() {
  const contextMenu = useOptionalContextMenu();
  if (!contextMenu) throw new Error("useContextMenu must be used inside ContextMenuProvider.");
  return contextMenu;
}

export function ContextMenuProvider({ children }: { children: ReactNode }) {
  const [activeMenu, setActiveMenu] = useState<ActiveMenu | null>(null);
  const [nativeMenu, setNativeMenu] = useState<ActiveNativeComposer | null>(null);
  const nativeMenuRef = useRef<ActiveNativeComposer | null>(null);
  const composerGesture = useRef<{ x: number; y: number; at: number } | null>(null);
  const activeMenuRef = useRef<ActiveMenu | null>(null);
  const nextId = useRef(0);
  const menuRef = useRef<HTMLDivElement | null>(null);

  const closeContextMenu = useCallback((id?: number, restoreFocus = true) => {
    const current = activeMenuRef.current;
    if (!current || (id !== undefined && current.id !== id)) return;
    activeMenuRef.current = null;
    setActiveMenu(null);
    current.onClose?.();
    if (restoreFocus && current.focusFirst && current.targetElement?.isConnected) current.targetElement.focus();
  }, []);

  const openContextMenu = useCallback((target: ContextMenuTarget, options: ContextMenuOpenOptions) => {
    activeMenuRef.current?.onClose?.();
    const next: ActiveMenu = {
      ...options,
      targetElement: options.targetElement ?? target.element,
      id: ++nextId.current,
      target,
      targetKey: contextMenuTargetKey(target),
    };
    activeMenuRef.current = next;
    setActiveMenu(next);
    return next.id;
  }, []);

  const replyNative = useCallback((id: number, commandId: number | null, useNative = false) =>
    invoke<void>("context_menu_native_reply", { id, commandId, useNative }), []);

  const closeNative = useCallback((selectedCommand?: number) => {
    const active = nativeMenuRef.current;
    if (!active) return;
    nativeMenuRef.current = null;
    setNativeMenu(null);
    // Preserve the full WebView2 edit/spell-check action. Completion is a
    // direct response to a user click, not an emulated DOM editor mutation.
    void replyNative(active.request.id, selectedCommand ?? null).catch((error) => {
      console.error("[composer-native-menu] cannot invoke native command", error);
    });
  }, [replyNative]);

  useEffect(() => {
    if (typeof document === "undefined") return;
    let removed = false;
    let unlisten: (() => void) | null = null;
    const record = (target: EventTarget | null, x: number, y: number) => {
      if (isComposerContextTarget(target)) composerGesture.current = { x, y, at: Date.now() };
      else composerGesture.current = null;
    };
    const onPointer = (event: PointerEvent) => {
      if (event.button === 2) record(event.target, event.clientX, event.clientY);
    };
    const onContext = (event: MouseEvent) => record(event.target, event.clientX, event.clientY);
    const onKeyboard = (event: KeyboardEvent) => {
      if (event.key !== "ContextMenu" && !(event.key === "F10" && event.shiftKey)) return;
      const target = event.target;
      const element = target && typeof (target as Element).getBoundingClientRect === "function" ? target as Element : null;
      const rect = element?.getBoundingClientRect();
      record(target, rect?.left ?? 0, rect?.bottom ?? 0);
    };
    document.addEventListener("pointerdown", onPointer, true);
    document.addEventListener("contextmenu", onContext, true);
    document.addEventListener("keydown", onKeyboard, true);
    void listen<NativeComposerRequest>("composer-native-context-menu", (event) => {
      const request = event.payload;
      const gesture = composerGesture.current;
      composerGesture.current = null;
      if (!request || !gesture || Date.now() - gesture.at > 2000) {
        // Non-composer fields retain their own native WebView2 menu.
        if (request) void replyNative(request.id, null, true);
        return;
      }
      if (nativeMenuRef.current) void replyNative(nativeMenuRef.current.request.id, null);
      const next = { request, x: gesture.x, y: gesture.y };
      nativeMenuRef.current = next;
      activeMenuRef.current = null;
      setActiveMenu(null);
      setNativeMenu(next);
    }).then((stop) => {
      if (removed) stop();
      else {
        unlisten = stop;
        void invoke<void>("context_menu_native_ready", { ready: true }).catch(() => {});
      }
    }).catch((error) => {
      console.error("[composer-native-menu] native event listener unavailable", error);
    });
    return () => {
      removed = true;
      unlisten?.();
      if (unlisten) void invoke<void>("context_menu_native_ready", { ready: false }).catch(() => {});
      document.removeEventListener("pointerdown", onPointer, true);
      document.removeEventListener("contextmenu", onContext, true);
      document.removeEventListener("keydown", onKeyboard, true);
      if (nativeMenuRef.current) void replyNative(nativeMenuRef.current.request.id, null, true);
      nativeMenuRef.current = null;
    };
  }, [replyNative]);

  useEffect(() => {
    if (!nativeMenu) return;
    const onPointer = (event: PointerEvent) => {
      if (event.target instanceof Element && event.target.closest("[data-context-menu-target='native-composer'], [data-native-composer-submenu]")) return;
      closeNative();
    };
    const onEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      closeNative();
    };
    const onBlur = () => closeNative();
    document.addEventListener("pointerdown", onPointer, true);
    document.addEventListener("keydown", onEscape, true);
    window.addEventListener("blur", onBlur);
    return () => {
      document.removeEventListener("pointerdown", onPointer, true);
      document.removeEventListener("keydown", onEscape, true);
      window.removeEventListener("blur", onBlur);
    };
  }, [nativeMenu, closeNative]);

  useEffect(() => {
    if (typeof document === "undefined") return;
    const onContextMenu = (event: MouseEvent) => {
      const intent = contextMenuIntentFromPointer(event);
      if (!intent) return;
      event.preventDefault();
      event.stopPropagation();
      openContextMenu(intent.target, intent.options);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      const intent = contextMenuIntentFromKeyboard(event);
      if (!intent) return;
      event.preventDefault();
      event.stopPropagation();
      openContextMenu(intent.target, intent.options);
    };
    document.addEventListener("contextmenu", onContextMenu, true);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("contextmenu", onContextMenu, true);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [openContextMenu]);

  useEffect(() => {
    if (!activeMenu || typeof document === "undefined") return;
    const id = activeMenu.id;
    const onEscape = (event: KeyboardEvent) => {
      if (!consumeContextMenuEscape(event)) return;
      closeContextMenu(id);
    };
    const onOutsidePointer = (event: PointerEvent) => {
      if (event.target instanceof Node && !menuRef.current?.contains(event.target)) closeContextMenu(id, false);
    };
    const onFocusLoss = () => closeContextMenu(id, false);
    const onNavigation = () => closeContextMenu(id, false);
    const onFocusIn = (event: FocusEvent) => {
      if (!(event.target instanceof Node)) return;
      if (menuRef.current?.contains(event.target) || activeMenu.targetElement?.contains(event.target)) return;
      closeContextMenu(id, false);
    };
    const observer = new MutationObserver(() => {
      const target = activeMenu.targetElement;
      if (!target?.isConnected || target.closest("[hidden], [aria-hidden='true']")) closeContextMenu(id, false);
      const current = target ? resolveContextMenuTarget(target) : null;
      if (current && contextMenuTargetKey(current) !== activeMenu.targetKey) closeContextMenu(id, false);
    });
    document.addEventListener("keydown", onEscape, true);
    document.addEventListener("pointerdown", onOutsidePointer, true);
    document.addEventListener("focusin", onFocusIn, true);
    window.addEventListener("blur", onFocusLoss);
    window.addEventListener("popstate", onNavigation);
    window.addEventListener("hashchange", onNavigation);
    document.addEventListener("visibilitychange", onNavigation);
    observer.observe(document.body, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ["hidden", "aria-hidden", "data-panel-mode", "data-code-mode-file", "data-code-mode-folder", "data-write-folder-file", "data-write-folder-kind", "data-write-folder-root", "data-writable-folder-path", "data-context-session-id", "data-folder-collapsed", "data-chat-message-id", "data-testid", "style"],
    });
    return () => {
      document.removeEventListener("keydown", onEscape, true);
      document.removeEventListener("pointerdown", onOutsidePointer, true);
      document.removeEventListener("focusin", onFocusIn, true);
      window.removeEventListener("blur", onFocusLoss);
      window.removeEventListener("popstate", onNavigation);
      window.removeEventListener("hashchange", onNavigation);
      document.removeEventListener("visibilitychange", onNavigation);
      observer.disconnect();
    };
  }, [activeMenu, closeContextMenu]);

  const contextValue = useMemo(() => ({ openContextMenu, closeContextMenu }), [openContextMenu, closeContextMenu]);

  return (
    <ContextMenuContext.Provider value={contextValue}>
      {children}
      {activeMenu && <ContextMenuRenderer
        key={activeMenu.id}
        menu={activeMenu}
        menuRef={menuRef}
        onClose={() => closeContextMenu(activeMenu.id)}
      />}
      {nativeMenu && <NativeComposerMenu
        request={nativeMenu.request}
        point={{ x: nativeMenu.x, y: nativeMenu.y }}
        onSelect={(command) => closeNative(command)}
        onClose={() => closeNative()}
      />}
    </ContextMenuContext.Provider>
  );
}
