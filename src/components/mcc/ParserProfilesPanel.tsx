import { useEffect, useMemo, useState } from "react";
import { RefreshCw, RotateCcw, SlidersHorizontal } from "lucide-react";
import type { ParserHintState, ParserNamedHint, ParserProfile, ParserReasoningTagHint } from "../../ipc/parserProfiles";
import { useParserProfilesStore } from "../../stores/parserProfilesStore";
import { Dropdown } from "../ui/Dropdown";
import { ParserProfilesOpenUIPreview } from "./ParserProfilesOpenUIPreview";

const OBS_LABELS: Record<string, string> = {
  ReasoningTagSeen: "Reasoning tag seen",
  ProviderReasoningFieldSeen: "Provider reasoning field",
  UnterminatedReasoningTag: "Unterminated reasoning tag",
  ToolCallShapeSeen: "Tool call shape",
  ToolCallRepairApplied: "Tool call repair",
  MalformedToolCallSeen: "Malformed tool call",
  StructuredCorrectionRequested: "Structured correction",
  StructuredCorrectionSucceeded: "Correction succeeded",
  StructuredCorrectionExhausted: "Correction exhausted",
  RuntimeNormalized: "Runtime normalized",
};

const STATE_COLOR: Record<ParserHintState, string> = {
  promoted: "var(--mode-accent)",
  candidate: "var(--status-amber)",
  observed: "var(--text-muted)",
  disabled: "var(--status-red)",
};

export function ParserProfilesPanel() {
  const profiles = useParserProfilesStore((state) => state.profiles);
  const detail = useParserProfilesStore((state) => state.detail);
  const selectedProfileKey = useParserProfilesStore((state) => state.selectedProfileKey);
  const loading = useParserProfilesStore((state) => state.loading);
  const error = useParserProfilesStore((state) => state.error);
  const load = useParserProfilesStore((state) => state.load);
  const select = useParserProfilesStore((state) => state.select);
  const setEnabled = useParserProfilesStore((state) => state.setEnabled);
  const reset = useParserProfilesStore((state) => state.reset);
  const [confirmingReset, setConfirmingReset] = useState(false);
  const [view, setView] = useState<"openui" | "classic">("openui");

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    if (!confirmingReset) return;
    const timer = window.setTimeout(() => setConfirmingReset(false), 4000);
    return () => window.clearTimeout(timer);
  }, [confirmingReset]);

  const selectedValue = selectedProfileKey ?? "";
  const observationCounts = useMemo(
    () => buildCountList(detail?.observationCounts ?? {}, OBS_LABELS),
    [detail?.observationCounts],
  );
  const repairPatterns = useMemo(
    () => buildCountList(detail?.repairPatternCounts ?? {}, null),
    [detail?.repairPatternCounts],
  );
  const malformedPatterns = useMemo(
    () => buildCountList(detail?.malformedPatternCounts ?? {}, null),
    [detail?.malformedPatternCounts],
  );

  const handleReset = () => {
    if (!detail) return;
    if (!confirmingReset) {
      setConfirmingReset(true);
      return;
    }
    setConfirmingReset(false);
    void reset(detail.profileKey);
  };

  return (
    <section className="flex min-h-0 flex-1 flex-col overflow-hidden bg-[var(--bg-base)]">
      <div className="flex min-h-0 flex-1 flex-col overflow-auto px-6 py-5">
        <div className="mx-auto flex w-full max-w-[1120px] flex-col gap-4">
          <div className="rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] p-4">
            <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
              <div className="flex items-center gap-2 text-title font-semibold text-[var(--text-primary)]">
                <SlidersHorizontal size={15} className="text-[var(--mode-accent)]" />
                <span>Parser Profiles</span>
              </div>
              <div className="flex items-center gap-1 rounded-panel border border-[var(--glass-border)] p-1" role="group" aria-label="Parser Profiles display">
                <button type="button" aria-pressed={view === "openui"} onClick={() => setView("openui")}
                  className={`rounded-panel px-3 py-1.5 text-ui ${view === "openui" ? "bg-[var(--glass-bg-faint)] font-semibold text-[var(--text-primary)]" : "text-[var(--text-secondary)]"}`}>
                  OpenUI preview
                </button>
                <button type="button" aria-pressed={view === "classic"} onClick={() => setView("classic")}
                  className={`rounded-panel px-3 py-1.5 text-ui ${view === "classic" ? "bg-[var(--glass-bg-faint)] font-semibold text-[var(--text-primary)]" : "text-[var(--text-secondary)]"}`}>
                  Classic
                </button>
              </div>
            </div>

            <div className="flex flex-wrap items-center gap-2">
              <Dropdown
                className="min-w-[280px] flex-1"
                value={selectedValue}
                onChange={(value) => void select(value || null)}
                placeholder={profiles.length ? "Select a parser profile" : "No profiles"}
                triggerClassName="h-9 rounded-panel px-3 text-body"
                options={profiles.map((profile) => ({
                  value: profile.profileKey,
                  label: `${profile.provider} / ${profile.modelId}`,
                }))}
              />
              <button
                type="button"
                onClick={() => void load()}
                className="inline-flex h-9 items-center justify-center gap-1.5 rounded-panel border border-[var(--border)] bg-[var(--bg-base)] px-3 text-body font-semibold text-[var(--mode-accent)]"
              >
                <RefreshCw size={13} className={loading ? "animate-spin" : ""} />
                Refresh
              </button>
            </div>

            {error ? <div className="mt-3 text-body font-semibold text-[var(--status-amber)]">{error}</div> : null}

            {!profiles.length && !loading ? (
              <div className="mt-4 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-base)] px-4 py-3 text-body text-[var(--text-secondary)]">
                No parser profiles recorded yet. Parser profiles are created automatically as models are used.
              </div>
            ) : null}

            {detail && view === "openui" ? (
              <div className="mt-4">
                <ParserProfilesOpenUIPreview profile={detail} />
              </div>
            ) : detail ? (
              <div className="mt-4 flex flex-col gap-4">
                <ProfileHeader
                  profile={detail}
                  confirmingReset={confirmingReset}
                  onConfirmingResetChange={setConfirmingReset}
                  onToggleEnabled={() => void setEnabled(detail.profileKey, !detail.enabled)}
                  onReset={handleReset}
                />

                <HintsSection
                  title="Reasoning Tags"
                  count={detail.preferredReasoningTags.length}
                  items={detail.preferredReasoningTags}
                  renderLabel={(hint) => `${hint.open}...${hint.close}`}
                />

                <HintsSection
                  title="Provider Reasoning Fields"
                  count={detail.providerReasoningFields.length}
                  items={detail.providerReasoningFields}
                  renderLabel={(hint) => hint.value}
                />

                <HintsSection
                  title="Tool Call Shape Hints"
                  count={detail.toolCallShapeHints.length}
                  items={detail.toolCallShapeHints}
                  renderLabel={(hint) => hint.value}
                />

                {observationCounts.length ? <CompactCountSection title="Observation Counts" items={observationCounts} /> : null}
                {repairPatterns.length ? <CompactCountSection title="Repair Patterns" items={repairPatterns} /> : null}
                {malformedPatterns.length ? <CompactCountSection title="Malformed Patterns" items={malformedPatterns} /> : null}
              </div>
            ) : null}
          </div>
        </div>
      </div>
    </section>
  );
}

function ProfileHeader({
  profile,
  confirmingReset,
  onConfirmingResetChange,
  onToggleEnabled,
  onReset,
}: {
  profile: ParserProfile;
  confirmingReset: boolean;
  onConfirmingResetChange: (value: boolean) => void;
  onToggleEnabled: () => void;
  onReset: () => void;
}) {
  return (
    <div className="rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--bg-base)] p-4">
      <div className="text-display font-semibold text-[var(--text-primary)]">
        {profile.provider} / {profile.modelId}
      </div>
      <div className="mt-1 text-body text-[var(--text-secondary)]">
        {profile.provider} / {profile.modelId}
      </div>
      <div className="mt-3 flex flex-wrap items-center gap-2">
        <span className="inline-flex items-center gap-2 rounded-panel border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] px-2.5 py-1 text-ui font-semibold text-[var(--text-primary)]">
          <span
            className="h-2 w-2 rounded-full"
            style={{ background: profile.enabled ? "var(--status-green)" : "var(--status-amber)" }}
          />
          {profile.enabled ? "Enabled" : "Disabled"}
        </span>
        <button
          type="button"
          onClick={onToggleEnabled}
          className="rounded-panel border border-[var(--border)] bg-[var(--glass-bg-faint)] px-3 py-1.5 text-ui font-semibold text-[var(--mode-accent)]"
        >
          {profile.enabled ? "Disable" : "Enable"}
        </button>
        <button
          type="button"
          onClick={onReset}
          onBlur={() => onConfirmingResetChange(false)}
          className="inline-flex items-center gap-1.5 rounded-panel border px-3 py-1.5 text-ui font-semibold"
          style={{
            borderColor: confirmingReset ? "var(--status-red)" : "var(--border)",
            color: confirmingReset ? "var(--status-red)" : "var(--text-secondary)",
            background: "var(--glass-bg-faint)",
          }}
        >
          <RotateCcw size={11} />
          {confirmingReset ? "Confirm Reset" : "Reset"}
        </button>
      </div>
    </div>
  );
}

function HintsSection<T extends ParserReasoningTagHint | ParserNamedHint>({
  title,
  count,
  items,
  renderLabel,
}: {
  title: string;
  count: number;
  items: T[];
  renderLabel: (hint: T) => string;
}) {
  if (!items.length) return null;

  return (
    <div className="flex flex-col gap-2">
      <div className="text-subhead font-semibold text-[var(--text-primary)]">
        {title} <span className="text-[var(--text-muted)]">({count})</span>
      </div>
      <div className="flex flex-col gap-2">
        {items.map((hint) => (
          <HintCard key={"value" in hint ? hint.value : `${hint.open}-${hint.close}`} hint={hint} label={renderLabel(hint)} />
        ))}
      </div>
    </div>
  );
}

function HintCard({ hint, label }: { hint: ParserReasoningTagHint | ParserNamedHint; label: string }) {
  const fillColor =
    hint.state === "promoted"
      ? "var(--mode-accent)"
      : hint.state === "candidate"
        ? "var(--status-amber)"
        : "var(--text-muted)";

  return (
    <div className="rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--bg-base)] p-3">
      <div className="mono text-body font-semibold text-[var(--text-primary)]">{label}</div>
      <div className="mt-2 flex flex-wrap items-center gap-3">
        <StateBadge state={hint.state} />
        <div className="min-w-[180px] flex-1">
          <div className="h-1 rounded-full bg-[var(--glass-bg-faint)]">
            <div
              className="h-1 rounded-full"
              style={{ width: `${Math.max(0, Math.min(100, hint.confidence * 100))}%`, background: fillColor }}
            />
          </div>
        </div>
        <span className="mono text-ui font-semibold text-[var(--text-secondary)]">
          {Math.round(hint.confidence * 100)}%
        </span>
      </div>
      <div className="mt-2 text-ui text-[var(--text-secondary)]">
        {hint.count} observations · {hint.distinctRequestCount} requests · {hint.contradictionCount} conflicts
      </div>
    </div>
  );
}

function StateBadge({ state }: { state: ParserHintState }) {
  return (
    <span
      className="inline-flex items-center rounded-panel border px-2 py-1 text-meta font-semibold uppercase"
      style={{
        borderColor: STATE_COLOR[state],
        color: STATE_COLOR[state],
        background: "var(--glass-bg-faint)",
      }}
    >
      {state}
    </span>
  );
}

function CompactCountSection({ title, items }: { title: string; items: Array<{ label: string; count: number }> }) {
  return (
    <div className="rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--bg-base)] p-3">
      <div className="mb-2 text-subhead font-semibold text-[var(--text-primary)]">{title}</div>
      <div className="flex flex-wrap gap-x-4 gap-y-1 text-ui text-[var(--text-secondary)]">
        {items.map((item) => (
          <span key={item.label}>
            {item.label}: {item.count}
          </span>
        ))}
      </div>
    </div>
  );
}

function buildCountList(values: Record<string, number>, labels: Record<string, string> | null) {
  return Object.entries(values)
    .filter(([, count]) => count > 0)
    .sort(([left], [right]) => left.localeCompare(right))
    .map(([key, count]) => ({
      label: labels?.[key] ?? key,
      count,
    }));
}
