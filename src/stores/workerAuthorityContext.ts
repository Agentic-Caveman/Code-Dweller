import { createContext, useContext } from "react";

/// The permission authority a delegated run's surface must represent.
///
/// A worker never owns permission authority. `agent_runs::run_turn` derives the
/// run's effective posture from its PARENT session on every turn and stamps it
/// into the run's tool metadata, so the worker surface must display — and must
/// not offer to edit — that parent posture. Without this context the composer
/// pill read the run session's own (never-configured) autonomous state and
/// claimed "Ask Permission" while the run actually executed Autonomous.
export interface WorkerAuthority {
  /// The parent chat session whose effective posture governs this run.
  parentSessionId: string;
  /// The run's display name (e.g. "CODING 2") for the inherited-mode label.
  runLabel: string;
}

const WorkerAuthorityContext = createContext<WorkerAuthority | null>(null);

export const WorkerAuthorityProvider = WorkerAuthorityContext.Provider;

/// Non-null on a delegated-run surface, where permission mode is inherited and
/// read-only. Null on ordinary chat surfaces, which own their mode.
export function useWorkerAuthority(): WorkerAuthority | null {
  return useContext(WorkerAuthorityContext);
}
