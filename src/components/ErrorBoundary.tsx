import { Component, type ErrorInfo, type ReactNode } from "react";
import { flushFrontendErrorLogs } from "../diagnostics/frontendErrorDiagnostics";

interface Props {
  children: ReactNode;
}

interface State {
  error: Error | null;
}

/**
 * Root render guard. Without it, any exception thrown during render unmounts the
 * whole tree to a blank white screen with no message and no recovery — invisible
 * to a user with no devtools. This catches the exception, logs it, and shows a
 * minimal fallback with a reload action instead. It only handles render-phase
 * errors; async/event-handler rejections are caught by the global handlers
 * installed in `main.tsx`.
 */
export class ErrorBoundary extends Component<Props, State> {
  state: State = { error: null };

  static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("[ErrorBoundary] render exception:", error, info.componentStack);
  }

  private handleReload = async () => {
    await flushFrontendErrorLogs();
    window.location.reload();
  };

  render() {
    const { error } = this.state;
    if (!error) return this.props.children;

    return (
      <div
        role="alert"
        data-error-boundary="true"
        style={{
          position: "fixed",
          inset: 0,
          zIndex: 9999,
          display: "flex",
          flexDirection: "column",
          alignItems: "center",
          justifyContent: "center",
          gap: 16,
          padding: 24,
          background: "var(--bg-primary, #0a0a0c)",
          color: "var(--text-primary, #e7e5e0)",
          fontFamily: '"JetBrains Mono", Consolas, monospace',
          textAlign: "center",
        }}
      >
        <div style={{ fontSize: 15, fontWeight: 600 }}>
          Code Dweller hit an unexpected error.
        </div>
        <div style={{ fontSize: 12.5, color: "var(--text-secondary, #a6a29a)", maxWidth: 560 }}>
          The view crashed but the app is still running. Reloading the window usually recovers
          without losing your saved sessions.
        </div>
        <pre
          style={{
            maxWidth: 560,
            maxHeight: 160,
            overflow: "auto",
            margin: 0,
            padding: "8px 12px",
            fontSize: 11,
            textAlign: "left",
            whiteSpace: "pre-wrap",
            borderRadius: 8,
            border: "1px solid rgba(217,85,85,0.38)",
            background: "rgba(22,22,25,0.94)",
            color: "var(--status-red, #d95555)",
          }}
        >
          {error.message || String(error)}
        </pre>
        <button
          data-error-boundary-reload="true"
          onClick={this.handleReload}
          style={{
            cursor: "pointer",
            padding: "8px 18px",
            fontSize: 12.5,
            borderRadius: 7,
            border: "1px solid rgba(217,85,85,0.4)",
            background: "transparent",
            color: "var(--text-primary, #e7e5e0)",
          }}
        >
          Reload window
        </button>
      </div>
    );
  }
}
