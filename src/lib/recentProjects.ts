import type { ProjectRecord, SessionMetadata } from "../ipc/sessions";
import { workspacePathIdentity } from "./workspacePathIdentity";

export interface RecentProject {
  workspaceRoot: string;
  lastUsedAt: string;
}

function projectKey(root: string): string {
  // Registered roots can use the Windows canonical \\?\ form while session
  // history uses ordinary drive/UNC paths. Both spellings identify one folder.
  return workspacePathIdentity(root.trim());
}

function timestamp(value: string | null | undefined): number {
  const parsed = Date.parse(value ?? "");
  return Number.isFinite(parsed) ? parsed : 0;
}

/**
 * Build the compact project picker from durable project registration plus
 * actual session use. A project used yesterday ranks ahead of one merely
 * registered last week, and a historical session can still surface a project
 * that is no longer in the registered-project list.
 */
export function recentProjects(
  projects: ProjectRecord[],
  sessions: SessionMetadata[],
  limit = 6,
): RecentProject[] {
  const byRoot = new Map<string, RecentProject>();

  const consider = (workspaceRoot: string | null | undefined, usedAt: string) => {
    const root = workspaceRoot?.trim();
    if (!root) return;
    const key = projectKey(root);
    const existing = byRoot.get(key);
    if (!existing || timestamp(usedAt) > timestamp(existing.lastUsedAt)) {
      byRoot.set(key, { workspaceRoot: root, lastUsedAt: usedAt });
    }
  };

  for (const project of projects) consider(project.workspaceRoot, project.createdAt);
  for (const session of sessions) {
    if (session.run || session.archived) continue;
    consider(session.workspaceRoot, session.updatedAt);
  }

  return [...byRoot.values()]
    .sort((left, right) => {
      const recency = timestamp(right.lastUsedAt) - timestamp(left.lastUsedAt);
      return recency || left.workspaceRoot.localeCompare(right.workspaceRoot);
    })
    .slice(0, Math.max(0, limit));
}
