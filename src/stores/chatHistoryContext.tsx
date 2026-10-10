import { createContext, useContext, type ReactNode } from "react";
import { type ChatHistoryStoreHook } from "./chatHistoryStore";

const ChatHistoryStoreContext = createContext<ChatHistoryStoreHook | null>(null);

export function ChatHistoryStoreProvider({
  store,
  children,
}: {
  store: ChatHistoryStoreHook;
  children: ReactNode;
}) {
  return (
    <ChatHistoryStoreContext.Provider value={store}>
      {children}
    </ChatHistoryStoreContext.Provider>
  );
}

/**
 * The store of the session this component's surface is displaying.
 *
 * Throws outside a provider rather than falling back to a shared instance. The
 * fallback used to return the module-scope store, which is how a component
 * rendered outside every surface silently read — and wrote — a session it had
 * no relationship to, indistinguishable at runtime from correct wiring.
 *
 * A component that renders outside a surface has no owner to inherit and must
 * say which session it means: `useFocusedSessionStore` for chrome describing
 * the session on screen, or an explicit `sessionId` prop.
 */
export function useChatHistoryStoreForSurface(): ChatHistoryStoreHook {
  const store = useContext(ChatHistoryStoreContext);
  if (!store) {
    throw new Error(
      "useChatHistoryStoreForSurface must be used inside a ChatHistoryStoreProvider — " +
        "chat state is owned by a session, and a surface renders one session's store.",
    );
  }
  return store;
}

/**
 * The surface's store when there is one, otherwise null.
 *
 * For a presentational card that *offers* something session-scoped — a button
 * that opens that session's diff — rather than reading session state to render
 * itself. Such a card must still render where no surface owns it (a snapshot
 * test, a preview), and it should offer nothing there rather than throw. This
 * is not a way around the owner rule: anything that reads or writes session
 * state still uses `useChatHistoryStoreForSurface`.
 */
export function useOptionalChatHistoryStore(): ChatHistoryStoreHook | null {
  return useContext(ChatHistoryStoreContext) ?? null;
}
