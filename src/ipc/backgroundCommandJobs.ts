import { invoke } from "../diagnostics/transitionInstrumentation";

export type BackgroundCommandStatus =
  | "starting"
  | "running"
  | "completed"
  | "failed"
  | "cancelled"
  | "lost";

export interface BackgroundCommandUiJob {
  activityTitle?: string | null;
  agentIntent?: string | null;
  handle: string;
  jobId: string;
  sessionId: string;
  requestId: string;
  toolCallId: string | null;
  agentId: string | null;
  origin: string | null;
  command: string;
  workspace: string | null;
  processId: number | null;
  status: BackgroundCommandStatus;
  stdout: string;
  stderr: string;
  stdoutArtifactRef: string | null;
  stderrArtifactRef: string | null;
  stdoutBytes: number;
  stderrBytes: number;
  stdoutTailTruncated: boolean;
  stderrTailTruncated: boolean;
  outputComplete: boolean;
  exitCode: number | null;
  nativeExitCode: number | null;
  startedAt: string;
  finishedAt: string | null;
  durationMs: number;
}

export interface BackgroundCommandOutputDetails {
  stdoutArtifactRef: string | null;
  stderrArtifactRef: string | null;
  stdoutBytes: number;
  stderrBytes: number;
  stdoutTail: string;
  stderrTail: string;
  stdoutTailTruncated: boolean;
  stderrTailTruncated: boolean;
  hasMoreStdout: boolean;
  hasMoreStderr: boolean;
  complete: boolean;
}

export interface BackgroundCommandSnapshot {
  handle: string;
  jobId: string;
  sessionId: string;
  requestId: string;
  toolCallId: string | null;
  agentId: string | null;
  origin: string | null;
  command: string;
  workspace: string | null;
  processId: number | null;
  status: BackgroundCommandStatus;
  stdout: string;
  stderr: string;
  nextCursor: number;
  nextStdoutCursor: number;
  nextStderrCursor: number;
  truncated: boolean;
  discardedStdoutBytes: number;
  discardedStderrBytes: number;
  exitCode: number | null;
  nativeExitCode: number | null;
  startedAt: string;
  finishedAt: string | null;
  durationMs: number;
  outputDetails: BackgroundCommandOutputDetails;
}

export interface BackgroundCommandOutputPage {
  stdout: string;
  stderr: string;
  nextStdoutCursor: number;
  nextStderrCursor: number;
  hasMoreStdout: boolean;
  hasMoreStderr: boolean;
  stdoutBytes: number;
  stderrBytes: number;
  complete: boolean;
  truncated: boolean;
}

export interface BackgroundCommandJobsSnapshot {
  jobs: BackgroundCommandUiJob[];
  hasHistory: boolean;
  hasEverBackgrounded: boolean;
}

export function listBackgroundCommandJobs(sessionId: string, workspace?: string) {
  return invoke<BackgroundCommandJobsSnapshot>("list_background_command_jobs", { sessionId, workspace });
}

export function cancelBackgroundCommandJob(sessionId: string, requestId: string, handle: string) {
  return invoke<boolean>("cancel_background_command_job", { sessionId, requestId, handle });
}

export function getBackgroundCommandJobSnapshot(
  sessionId: string,
  requestId: string,
  handle: string,
) {
  return invoke<BackgroundCommandSnapshot>("get_background_command_job_snapshot", {
    sessionId,
    requestId,
    handle,
  });
}

export function readBackgroundCommandOutput(
  sessionId: string,
  requestId: string,
  handle: string,
  stdoutCursor: number,
  stderrCursor: number,
) {
  return invoke<BackgroundCommandOutputPage>("read_background_command_output", {
    sessionId,
    requestId,
    handle,
    stdoutCursor,
    stderrCursor,
  });
}

/** Read output from the same managed execution while it is still running in
 * the foreground. The backend resolves the handle from the owning
 * session/request/tool-call triple; it never exposes another session's job. */
export function readManagedToolCallOutput(
  sessionId: string,
  requestId: string,
  toolCallId: string,
  stdoutCursor: number,
  stderrCursor: number,
) {
  return invoke<BackgroundCommandOutputPage | null>("read_managed_tool_call_output", {
    sessionId, requestId, toolCallId, stdoutCursor, stderrCursor,
  });
}
