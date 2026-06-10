
import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { ensureToolTimelineSubscription } from "./stores/toolTimelineStore";

// Start the tool-timeline assembler so backend execution events accumulate onto
// the correct host chat message. Listen-only; the renderer never emits events.
void ensureToolTimelineSubscription();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
