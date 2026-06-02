import { useEffect, useState, type ReactNode } from "react";
import { Pencil, Save, Star, Trash2, X } from "lucide-react";
import { useKnowledgeStore } from "../stores/knowledgeStore";
import type { KnowledgeNode } from "../ipc/knowledge";

function formatDate(iso: string): string {
  try {
    return new Date(iso).toLocaleDateString(undefined, {
      year: "numeric",
      month: "short",
      day: "numeric",
    });
  } catch {
    return iso;
  }
}

export function KnowledgeGraphPanel() {
  const {
    userModelNodes,
    registry,
    loaded,
    loading,
    error,
    load,
    toggleBookmark,
    correctNode,
    deleteNode,
  } = useKnowledgeStore();
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draftContent, setDraftContent] = useState("");

  useEffect(() => {
    void load().catch(() => undefined);
  }, [load]);

  function beginEdit(node: KnowledgeNode) {
    setEditingId(node.nodeId);
    setDraftContent(node.content);
  }

  async function saveEdit(node: KnowledgeNode) {
    await correctNode(node.nodeId, { content: draftContent });
    setEditingId(null);
    setDraftContent("");
  }

  async function removeNode(node: KnowledgeNode) {
    if (!window.confirm(`Delete "${node.title}"?`)) return;
    await deleteNode(node.nodeId);
  }

  return (
    <section
      data-knowledge-panel="true"
      data-loaded={loaded}
      data-user-model-count={userModelNodes.length}
      data-node-types={registry?.nodeTypes.length ?? 0}
      data-edge-types={registry?.edgeTypes.length ?? 0}
      className="mb-4 rounded-[8px] border border-[var(--glass-border)] bg-[rgba(13,27,46,0.4)] px-[18px] py-4"
    >
      <div className="mb-3.5 flex items-start justify-between gap-3">
        <div>
          <div className="text-[14px] font-semibold text-[var(--text-primary)]">Knowledge Graph</div>
          <div className="mt-1 text-[11.5px] text-[var(--text-muted)]">
            {registry
              ? `${registry.nodeTypes.length} node types · ${registry.edgeTypes.length} edge types`
              : "Loading registry"}
          </div>
        </div>
        <button
          type="button"
          onClick={() => void load().catch(() => undefined)}
          className="rounded-[6px] border border-[var(--border)] px-2.5 py-1.5 text-[11px] font-semibold text-[var(--text-secondary)]"
        >
          Refresh
        </button>
      </div>

      {loading && <div className="py-3 text-[12px] text-[var(--text-muted)]">Loading...</div>}
      {error && <div className="py-3 text-[12px] text-[var(--status-red)]">{error}</div>}
      {!loading && loaded && userModelNodes.length === 0 && (
        <div className="py-3 text-[12px] text-[var(--text-muted)]">No user-model nodes yet.</div>
      )}

      {userModelNodes.length > 0 && (
        <div className="flex flex-col gap-2.5">
          {userModelNodes.map((node) => {
            const isEditing = editingId === node.nodeId;
            return (
              <article
                key={node.nodeId}
                data-knowledge-node={node.nodeId}
                data-bookmarked={node.bookmarked}
                className="rounded-[8px] border border-[var(--glass-border)] bg-[rgba(8,16,28,0.35)] p-3"
              >
                <header className="mb-2 flex items-start justify-between gap-3">
                  <div className="min-w-0">
                    <div className="truncate text-[13px] font-semibold text-[var(--text-primary)]">{node.title}</div>
                    <div className="mt-1 flex flex-wrap items-center gap-2 text-[10.5px] text-[var(--text-muted)]">
                      <span className="rounded-[4px] border border-[var(--border)] px-1.5 py-0.5 uppercase">
                        {node.type}
                      </span>
                      <span>confidence {node.confidence.toFixed(2)}</span>
                      <span>accessed {node.accessCount}</span>
                      <span>updated {formatDate(node.updatedAt)}</span>
                    </div>
                  </div>
                  <div className="flex shrink-0 gap-1">
                    <IconButton
                      title={node.bookmarked ? "Unbookmark" : "Bookmark"}
                      onClick={() => void toggleBookmark(node)}
                    >
                      <Star size={13} fill={node.bookmarked ? "currentColor" : "none"} />
                    </IconButton>
                    {isEditing ? (
                      <>
                        <IconButton title="Save" onClick={() => void saveEdit(node)}>
                          <Save size={13} />
                        </IconButton>
                        <IconButton title="Cancel" onClick={() => setEditingId(null)}>
                          <X size={13} />
                        </IconButton>
                      </>
                    ) : (
                      <IconButton title="Edit" onClick={() => beginEdit(node)}>
                        <Pencil size={13} />
                      </IconButton>
                    )}
                    <IconButton title="Delete" danger onClick={() => void removeNode(node)}>
                      <Trash2 size={13} />
                    </IconButton>
                  </div>
                </header>
                <p className="mb-2 text-[12px] leading-[1.45] text-[var(--text-secondary)]">{node.summary}</p>
                {isEditing ? (
                  <textarea
                    className="min-h-[118px] w-full rounded-[7px] border border-[var(--border)] bg-[rgba(20,34,54,0.55)] p-2 text-[11.5px] leading-[1.45] text-[var(--text-primary)] outline-none"
                    value={draftContent}
                    onChange={(event) => setDraftContent(event.target.value)}
                  />
                ) : (
                  <pre className="max-h-[132px] overflow-auto whitespace-pre-wrap text-[11.5px] leading-[1.45] text-[var(--text-muted)]">
                    {node.content}
                  </pre>
                )}
              </article>
            );
          })}
        </div>
      )}
    </section>
  );
}

function IconButton({
  title,
  danger = false,
  onClick,
  children,
}: {
  title: string;
  danger?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      title={title}
      aria-label={title}
      onClick={onClick}
      className="grid h-7 w-7 place-items-center rounded-[6px] border"
      style={{
        borderColor: danger ? "rgba(217,85,85,0.28)" : "var(--border)",
        color: danger ? "var(--status-red)" : "var(--text-secondary)",
        background: "rgba(8,16,28,0.42)",
      }}
    >
      {children}
    </button>
  );
}
