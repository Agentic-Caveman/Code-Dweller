import type { ModelSwitchProvenance } from "../ipc/executionStream";

type TimelineEntry =
  | { kind: "message"; message: { role: string; requestId?: string; createdAt: number } }
  | { kind: "modelSwitch"; record: ModelSwitchProvenance }
  | { kind: "pulseFailure"; run: { finishedAt?: string | null; scheduledAt: string } };

function entryTimestamp(entry: TimelineEntry): number {
  return entry.kind === "message" ? entry.message.createdAt
    : Date.parse(entry.kind === "modelSwitch" ? entry.record.timestamp ?? ""
      : entry.run.finishedAt ?? entry.run.scheduledAt);
}

/** Assistant messages are created when a turn starts, not when its answer
 * finishes. A model switch recorded during that turn must appear before its
 * answer, not after the answer just because the switch timestamp is later.
 * Request identity is authoritative; timestamps locate unassociated events. */
export function modelSwitchInsertionIndex(
  entries: readonly TimelineEntry[],
  record: ModelSwitchProvenance,
): number {
  if (record.requestId) {
    const assistantIndex = entries.findIndex((entry) =>
      entry.kind === "message"
      && entry.message.role === "assistant"
      && entry.message.requestId === record.requestId);
    if (assistantIndex !== -1) return assistantIndex;
  }

  const at = Date.parse(record.timestamp ?? "");
  if (!Number.isFinite(at)) return entries.length;
  let position = 0;
  for (let index = 0; index < entries.length; index++) {
    const time = entryTimestamp(entries[index]);
    if (Number.isFinite(time) && time <= at) position = index + 1;
  }
  return position;
}
