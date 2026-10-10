/**
 * An attached folder is a reference, not a payload.
 *
 * Inlining a folder's files would flood the context with whatever happens to
 * be in it; naming the folder lets the agent read what it needs with its
 * ordinary tools, under the ordinary permission rules for paths outside the
 * project. Nothing about attaching it grants access.
 */
export function folderSourceLabel(path: string): string {
  const parts = path.split(/[\\/]+/).filter(Boolean);
  return `${parts[parts.length - 1] ?? path}/`;
}

export function folderSourceText(path: string): string {
  return [
    "[ATTACHED FOLDER]",
    `Path: ${path}`,
    "Reference material: read the files that matter with the normal file tools. Nothing from it was inlined, and attaching it grants no extra access.",
    "[/ATTACHED FOLDER]",
  ].join("\n");
}
