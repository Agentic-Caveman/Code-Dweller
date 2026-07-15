
import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { ensureToolTimelineSubscription } from "./stores/toolTimelineStore";
import { usePlanArtifactStore } from "./stores/planArtifactStore";
import { loadAllPanelBounds } from "./panels/panelController";
// Start the tool-timeline assembler so backend execution events accumulate onto
// the correct host chat message. Listen-only; the renderer never emits events.
void ensureToolTimelineSubscription();

// Subscribe the plan-gate artifact store for the app's whole lifetime. It used
// to subscribe on viewport-panel mount, which dropped planArtifactCreated
// events (no replay) whenever the panel was closed during planning — leaving
// the paused run with no acceptance UI anywhere.
usePlanArtifactStore.getState().ensureSubscribed();

// Hydrate docked panel bounds from the store so they restore the user's resized widths.
void loadAllPanelBounds();
// Global capture for errors that escape React's render path (event handlers,
// timers, and unhandled promise rejections). Without these, such failures are
// invisible — no white screen, just silently dropped work. We log them through
// a single structured path rather than toasting, so harmless background-refresh
// rejections do not become user-facing noise; genuinely user-visible failures
// are surfaced explicitly at their source (e.g. backend `errorOccurred` events).
window.addEventListener("error", (event) => {
  console.error("[global] uncaught error:", event.error ?? event.message);
});
window.addEventListener("unhandledrejection", (event) => {
  console.error("[global] unhandled promise rejection:", event.reason);
});

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <ErrorBoundary>
      <App />
    </ErrorBoundary>
  </React.StrictMode>,
);
