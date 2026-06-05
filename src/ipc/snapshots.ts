import { invoke } from "../diagnostics/transitionInstrumentation";

export const SNAPSHOT_COMMANDS = {
  create: "snapshot_create",
  restore: "snapshot_restore",
  list: "snapshot_list",
  runProbe: "snapshot_run_probe",
} as const;

export interface SnapshotMetadata {
  id: string;
  timestamp: string;
  trigger: string;
  size: number;
}

export interface SnapshotRestoreResult {
  restoredSnapshotId: string;
  preRestoreSnapshotId: string;
  restored: boolean;
  dataRoot: string;
  timestamp: string;
}

export interface SnapshotProbeSummary {
  chunk: "T-04";
  dataRoot: string;
  createId: string;
  createTrigger: string;
  manifestHasFields: boolean;
  correctDirStructure: boolean;
  modelsExcluded: boolean;
  restoreCreatedPreSnapshot: boolean;
  restoreAbortedOnPreSnapshotFailure: boolean;
  statePreservedAfterAbort: boolean;
  listSortedNewestFirst: boolean;
  snapshotCreatedEventInLog: boolean;
  snapshotFailedEventEmitted: boolean;
  snapshotFailedNotPanic: boolean;
  writePermissionErrorCode: string;
  includedDirs: string[];
  excludedDirs: string[];
  timestamp: string;
}

export async function createSnapshot(trigger: string): Promise<SnapshotMetadata> {
  return invoke<SnapshotMetadata>(SNAPSHOT_COMMANDS.create, { trigger });
}

export async function restoreSnapshot(id: string): Promise<SnapshotRestoreResult> {
  return invoke<SnapshotRestoreResult>(SNAPSHOT_COMMANDS.restore, { id });
}

export async function listSnapshots(): Promise<SnapshotMetadata[]> {
  return invoke<SnapshotMetadata[]>(SNAPSHOT_COMMANDS.list);
}

export async function runSnapshotProbe(): Promise<SnapshotProbeSummary> {
  return invoke<SnapshotProbeSummary>(SNAPSHOT_COMMANDS.runProbe);
}
