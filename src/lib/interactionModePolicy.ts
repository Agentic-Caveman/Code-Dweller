import type { InteractionMode } from "../stores/chatHistoryStore";

/**
 * What each interaction mode promotes, and how technically it speaks.
 *
 * The three modes are three levels of participation in one durable system, not
 * three capability sets. Caveman is vocabulary-reduced, never
 * capability-reduced: a Caveman session can still delegate, isolate, edit and
 * open every advanced surface. The mode decides only what is promoted, which
 * words the UI uses, and how much implementation detail shows by default.
 *
 * This module is presentation policy and nothing else. It must never hold —
 * or be read to decide — permissions, tool authorization, Flint capability,
 * workspace isolation, project binding, R/M/W placement, or whether a
 * Subagent may exist. Those stay backend-owned and identical in every mode;
 * `interactionModePolicy.test.ts` holds that line.
 */
export type ModeRole = "chat" | "project_automation" | "codebase_workflow";

/** How deep a rendering goes: a human outcome, operational evidence, or the
 *  full technical record. The stored data is identical at every level. */
export type DetailLevel = "summary" | "compact" | "full";
export type WorkspaceInterface = "office" | "coding";

/**
 * When a created file brings the Artifacts panel in on its own.
 *
 * - `created_documents`: a document the agent created arrives even if the
 *   answer forgets to name it (the write evidence is authoritative).
 * - `presented_created`: a created file arrives when the answer hands it over
 *   by name.
 * - `presented_created_documents`: as above, but only for documents — a new
 *   source file during code work is implementation, not a deliverable.
 */
export type ArtifactArrival = "created_documents" | "presented_created" | "presented_created_documents";

export interface ModeExperiencePolicy {
  role: ModeRole;
  /** One Code Dweller Workspace, with Office and Coding presentations. */
  workspaceTitle: "Workspace";
  workspaceInterface: WorkspaceInterface;

  toolDetail: "human" | "operational" | "technical";
  evidenceDetail: DetailLevel;
  diffDetail: DetailLevel;
  artifactPresentation: "simple" | "workflow" | "full";

  promoteSubagents: boolean;
  promoteCode: boolean;
  promoteGit: boolean;
  promoteLiveDiff: boolean;
  promoteTerminal: boolean;

  autoOpenCreatedDocuments: boolean;
  artifactArrival: ArtifactArrival;
}

const POLICIES: Record<InteractionMode, ModeExperiencePolicy> = {
  caveman: {
    role: "chat",
    workspaceTitle: "Workspace",
    workspaceInterface: "office",
    toolDetail: "human",
    evidenceDetail: "summary",
    diffDetail: "summary",
    artifactPresentation: "simple",
    promoteSubagents: false,
    promoteCode: false,
    promoteGit: false,
    promoteLiveDiff: false,
    promoteTerminal: false,
    autoOpenCreatedDocuments: true,
    artifactArrival: "created_documents",
  },
  agentic: {
    role: "project_automation",
    workspaceTitle: "Workspace",
    workspaceInterface: "coding",
    toolDetail: "operational",
    evidenceDetail: "compact",
    diffDetail: "compact",
    artifactPresentation: "workflow",
    promoteSubagents: true,
    promoteCode: false,
    promoteGit: false,
    promoteLiveDiff: true,
    promoteTerminal: false,
    autoOpenCreatedDocuments: true,
    artifactArrival: "presented_created",
  },
  code: {
    role: "codebase_workflow",
    workspaceTitle: "Workspace",
    workspaceInterface: "coding",
    toolDetail: "technical",
    evidenceDetail: "full",
    diffDetail: "full",
    artifactPresentation: "full",
    promoteSubagents: true,
    promoteCode: true,
    promoteGit: true,
    promoteLiveDiff: true,
    promoteTerminal: true,
    autoOpenCreatedDocuments: false,
    artifactArrival: "presented_created_documents",
  },
};

/** A renderer handed no mode (a store-free surface, a test) keeps the full
 *  technical presentation it had before modes projected anything. */
export function modeExperiencePolicy(mode: InteractionMode | null | undefined): ModeExperiencePolicy {
  return POLICIES[mode ?? "code"] ?? POLICIES.code;
}
