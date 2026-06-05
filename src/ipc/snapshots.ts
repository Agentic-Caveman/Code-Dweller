import { invoke } from "../diagnostics/transitionInstrumentation";

export const SNAPSHOT_COMMANDS = {
  create: "snapshot_create",
  restore: "snapshot_restore",
  list: "snapshot_list",} as const;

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



export async function createSnapshot(trigger: string): Promise<SnapshotMetadata> {
  return invoke<SnapshotMetadata>(SNAPSHOT_COMMANDS.create, { trigger });
}

export async function restoreSnapshot(id: string): Promise<SnapshotRestoreResult> {
  return invoke<SnapshotRestoreResult>(SNAPSHOT_COMMANDS.restore, { id });
}

export async function listSnapshots(): Promise<SnapshotMetadata[]> {
  return invoke<SnapshotMetadata[]>(SNAPSHOT_COMMANDS.list);
}
