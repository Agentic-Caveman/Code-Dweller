import { useMemo } from "react";
import { modeChange, parseGitDiffFiles, parseGitDiffLines } from "../../lib/gitDiffModel";
import { LiveDiffFileHeader } from "../LiveDiffFileHeader";
import { DiffRowsView, type DiffLayout } from "./DiffRowsView";

/**
 * A whole patch — one file or many — rendered as real diff bodies.
 *
 * Expanding a diff used to drop the reader from the Live Diff panel's rendered
 * body into the raw patch text: `diff --git` and `index` lines as content, no
 * line numbers, no highlighting. Expanding should show *more* of the same
 * thing, not something worse, so the overlay renders each file section through
 * the same header and body the panel uses.
 */

/** Past this the overlay renders plain text: see {@link isPatchTooLargeToRender}. */
const MAX_RENDERED_PATCH_BYTES = 600_000;

/**
 * Whether a patch is too large to render as structured rows. Every caller
 * passes a bounded patch (the backend pages the working-tree diff and
 * truncates applied-diff previews), but "bounded" is not "small", and the
 * rendered body is not virtualized — so past this size the caller keeps its
 * virtualized plain-text fallback rather than building tens of thousands of
 * DOM rows.
 */
export function isPatchTooLargeToRender(patch: string): boolean {
  return patch.length > MAX_RENDERED_PATCH_BYTES;
}

export function PatchView({ patch, layout, wrap }: { patch: string; layout?: DiffLayout; wrap?: boolean }) {
  const files = useMemo(() => parseGitDiffFiles(patch), [patch]);
  const bareLines = useMemo(
    () => (files.length === 0 ? parseGitDiffLines(patch) : []),
    [files.length, patch],
  );

  // A body with no `diff --git` sections is a single file's hunks on their
  // own, which several callers produce; render it without inventing a header.
  if (files.length === 0) {
    return <DiffRowsView lines={bareLines} dataTag="patch" layout={layout} wrap={wrap} />;
  }

  return (
    <div data-patch-view="true" className="h-full overflow-auto">
      {files.map((file, index) => (
        <article
          key={`${file.path}-${file.oldPath ?? ""}-${index}`}
          data-patch-view-file={file.path}
          className={index > 0 ? "mt-2 border-t border-[var(--glass-border)] pt-1" : undefined}
        >
          <LiveDiffFileHeader
            path={file.path}
            oldPath={file.oldPath}
            added={file.added}
            removed={file.removed}
            status={file.status}
            mode={modeChange(file.metadata)}
          />
          {file.hunks.length > 0 ? (
            <DiffRowsView lines={file.hunks} dataTag="patch" path={file.path} layout={layout} wrap={wrap} />
          ) : (
            <div className="px-3 py-1.5 text-label text-[var(--text-muted)]">No textual hunks.</div>
          )}
        </article>
      ))}
    </div>
  );
}
