
import React from "react";
import ReactDOM from "react-dom/client";
import { getCurrentWindow } from "@tauri-apps/api/window";
import App from "./App";
import { LlamaServerMonitor } from "./components/mcc/LlamaServerMonitor";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { ContextMenuProvider } from "./components/contextMenu/ContextMenuProvider";
import { NativeOverlaySuppressionRuntime } from "./components/NativeOverlaySuppressionRuntime";
import { TitleTooltipLayer } from "./components/TitleTooltipLayer";
import { HelpTooltipLayer } from "./components/HelpTooltipLayer";
import { ensureToolTimelineSubscription } from "./stores/toolTimelineStore";
import { usePlanArtifactStore } from "./stores/planArtifactStore";
import { ensureSessionAttentionSubscription } from "./stores/sessionAttentionStore";
import { ensureBrowserActivitySubscription } from "./stores/browserActivityStore";
import { installBrowserDefaultViewportSync } from "./lib/browserDefaultViewport";
import { ensureResultArrivalPresenter } from "./lib/resultArrivalPresenter";
import { installPerformanceMeasureCloneGuard } from "./diagnostics/performanceMeasureGuard";
import { installUiLagFlightRecorder } from "./diagnostics/uiLagFlightRecorder";
import { installUiPerformanceBenchmark } from "./diagnostics/uiPerformanceBenchmark";
import { executionEventBridgeStats } from "./ipc/executionStream";
import { findCodeModeStore } from "./stores/codeModeStore";
import { recordFrontendError } from "./diagnostics/frontendErrorDiagnostics";

const monitorParams = new URLSearchParams(window.location.search);
const monitorMode = monitorParams.get("llamaMonitor") === "1";

// A read-only monitor is not a second chat workstation.
if (!monitorMode) {
if (import.meta.env.DEV) installPerformanceMeasureCloneGuard();
if (import.meta.env.DEV && "__TAURI_INTERNALS__" in globalThis) installUiLagFlightRecorder();
// The benchmark toolbar is opt-in even in normal development. Leave the
// underlying lag flight recorder active, but do not occupy chat chrome unless
// explicitly benchmarking: VITE_UI_PERFORMANCE_BENCHMARK=true bun tauri dev.
if (import.meta.env.DEV && import.meta.env.VITE_UI_PERFORMANCE_BENCHMARK === "true" && "__TAURI_INTERNALS__" in globalThis) {
  installUiPerformanceBenchmark("after-dev", () => executionEventBridgeStats().subscribers);
}

// Subscribe the workflow coordinator store before any panel mounts so status
// events and completed-message delivery pokes are never lost. Listen-only.
void ensureSessionAttentionSubscription();

ensureBrowserActivitySubscription();
const stopBrowserViewportSync = installBrowserDefaultViewportSync();
if (import.meta.hot) import.meta.hot.dispose(stopBrowserViewportSync);

// A file the agent wrote, or a plan waiting on a decision, brings the
// Artifacts panel in. A filename it merely mentioned does not.
ensureResultArrivalPresenter();

if (import.meta.env.DEV && "__TAURI_INTERNALS__" in globalThis) {
  void import("@tauri-apps/api/core").then(({ invoke }) => {
    Object.defineProperty(globalThis, "probeChatgptSubscriptionImageGeneration", {
      configurable: true,
      // Optional args drive image-generation spec §8.1 parameter probing:
      //   probeChatgptSubscriptionImageGeneration({ size: "1536x1024" })
      //   probeChatgptSubscriptionImageGeneration({ size: null })   // omit the key
      // No arguments keeps the original capability probe exactly as it was.
      value: (toolOverrides?: Record<string, unknown>, prompt?: string) =>
        invoke("probe_chatgpt_subscription_image_generation", { toolOverrides, prompt }),
    });
    Object.defineProperty(globalThis, "probeCodeModeSourceState", {
      configurable: true,
      value: (sessionId: string) => {
        const store = findCodeModeStore(sessionId);
        if (!store) throw new Error(`Code Mode store is unavailable for ${sessionId}`);
        const state = store.getState();
        return {
          observedReadKeys: Object.keys(state.observedReads).sort(),
          pendingDiffPaths: state.pendingDiffs.map((diff) => diff.path).sort(),
          appliedDiffPaths: state.appliedDiffs.map((diff) => diff.path).sort(),
          activeFileObservationPath: state.activeFileObservation?.path ?? null,
        };
      },
    });
  });
}

// Start the tool-timeline assembler so backend execution events accumulate onto
// the correct host chat message. Listen-only; the renderer never emits events.
void ensureToolTimelineSubscription();

// Subscribe the plan-gate artifact store for the app's whole lifetime. It used
// to subscribe on a secondary-panel mount, which dropped planArtifactCreated
// events (no replay) whenever the panel was closed during planning — leaving
// the paused run with no acceptance UI anywhere.
// Boot only opens the event subscription; there is no session yet, so there is
// nothing to recover for. A surface recovers its own parked plan when it mounts.
usePlanArtifactStore.getState().ensureSubscribed(null);
}

// Global capture for errors that escape React's render path (event handlers,
// timers, and unhandled promise rejections). Without these, such failures are
// invisible — no white screen, just silently dropped work. We log them through
// a single structured path rather than toasting, so harmless background-refresh
// rejections do not become user-facing noise; genuinely user-visible failures
// are surfaced explicitly at their source (e.g. backend `errorOccurred` events).
// `event.error ?? event.message` collapses to an empty log line whenever the
// thrown value is nullish or a non-Error, which is exactly the case that most
// needs diagnosing: a renderer-killing exception that reports as "Uncaught" with
// no payload tells us nothing about where it came from. Describe the value
// defensively and always emit the event's own source coordinates, which are
// present even when the thrown value is not.
function describeThrown(value: unknown): string {
  if (value instanceof Error) return `${value.name}: ${value.message}\n${value.stack ?? "(no stack)"}`;
  if (value === undefined) return "undefined (a non-Error value was thrown)";
  if (value === null) return "null (a non-Error value was thrown)";
  try {
    return `${typeof value}: ${JSON.stringify(value)}`;
  } catch {
    return `${typeof value}: ${String(value)}`;
  }
}

window.addEventListener("error", (event) => {
  recordFrontendError("window-error", event.error ?? event.message, {
    source: `${event.filename || "unknown"}:${event.lineno}:${event.colno}`,
  });
  console.error(
    "[global] uncaught error:",
    describeThrown(event.error),
    `\n  message: ${event.message || "(empty)"}`,
    `\n  source: ${event.filename || "(unknown)"}:${event.lineno}:${event.colno}`,
    "\n  raw event:",
    event,
  );
});
window.addEventListener("unhandledrejection", (event) => {
  recordFrontendError("unhandled-rejection", event.reason);
  console.error("[global] unhandled promise rejection:", describeThrown(event.reason), "\n  raw reason:", event.reason);
});

// React 19 reports render-path failures through these root callbacks and gives
// each one a component stack, which `window.onerror` does not carry. Without
// them an exception that kills the tree is indistinguishable from one thrown by
// a timer or event handler, and the ErrorBoundary only ever sees the caught kind.
const root = ReactDOM.createRoot(document.getElementById("root") as HTMLElement, {
  onUncaughtError: (error, errorInfo) => {
    recordFrontendError("react-uncaught", error, { componentStack: errorInfo.componentStack });
    console.error("[react] UNCAUGHT (tree torn down):", describeThrown(error), "\n  componentStack:", errorInfo.componentStack);
  },
  onCaughtError: (error, errorInfo) => {
    recordFrontendError("react-caught", error, { componentStack: errorInfo.componentStack });
    console.error("[react] caught by a boundary:", describeThrown(error), "\n  componentStack:", errorInfo.componentStack);
  },
  onRecoverableError: (error, errorInfo) => {
    recordFrontendError("react-recoverable", error, { componentStack: errorInfo.componentStack });
    console.warn("[react] recoverable:", describeThrown(error), "\n  componentStack:", errorInfo.componentStack);
  },
});
root.render(
  <React.StrictMode>
    <ErrorBoundary>
      {monitorMode ? <LlamaServerMonitor initialServerId={monitorParams.get("serverId") ?? undefined} /> : (
        <ContextMenuProvider>
          <NativeOverlaySuppressionRuntime />
          <TitleTooltipLayer />
          <HelpTooltipLayer />
          <App />
        </ContextMenuProvider>
      )}
    </ErrorBoundary>
  </React.StrictMode>,
);
// The window is created hidden so the webview's default white page is never on
// screen — that flash was the whole of the app's first impression. Reveal it
// once React has painted a frame. The backend shows it regardless after a few
// seconds, so a frontend that fails to boot still leaves a visible window.
if ("__TAURI_INTERNALS__" in globalThis) {
  requestAnimationFrame(() => {
    requestAnimationFrame(() => {
      void getCurrentWindow().show().catch(() => undefined);
    });
  });
}
