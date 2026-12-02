import { createContext, useContext, useEffect, useMemo, useRef, useState } from "react";
import { Renderer, createLibrary, defineComponent } from "@openuidev/react-lang";
import { z } from "zod/v4";
import { CheckCircle2, ChevronDown, ChevronUp, Eye, FlaskConical, Info, RotateCcw } from "lucide-react";
import type { ParserNamedHint, ParserProfile, ParserReasoningTagHint } from "../../ipc/parserProfiles";

// Controls are trusted application callbacks, not actions in the rendered
// OpenUI program. Profile data cannot supply an action or a target profile.
type ProfileActions = {
  onToggleEnabled: () => Promise<void>;
  onReset: () => Promise<void>;
};
const ProfileActionsContext = createContext<ProfileActions | null>(null);

function ProfileControls({ enabled, appliedCount }: { enabled: boolean; appliedCount: number }) {
  const actions = useContext(ProfileActionsContext);
  const [confirmingReset, setConfirmingReset] = useState(false);
  const [busy, setBusy] = useState(false);
  const running = useRef(false);
  useEffect(() => {
    if (!confirmingReset) return;
    const timer = setTimeout(() => setConfirmingReset(false), 4000);
    return () => clearTimeout(timer);
  }, [confirmingReset]);
  const perform = async (action: () => Promise<void>) => {
    if (running.current) return;
    running.current = true;
    setConfirmingReset(false);
    setBusy(true);
    try { await action(); }
    finally { running.current = false; setBusy(false); }
  };
  return (
    <div className="flex flex-col gap-3 rounded-panel border border-[var(--glass-border)] p-4">
      <div className="font-semibold">Profile settings</div>
      <p className="text-body text-[var(--text-secondary)]">
        The backend profile is {enabled ? "enabled" : "disabled"}. {appliedCount} promoted reasoning-tag
        {appliedCount === 1 ? " hint is" : " hints are"} eligible to influence parsing.
        Recorded tool-call source hints are observational only.
      </p>
      {actions && (
        <div className="flex flex-wrap gap-2">
          <button type="button" disabled={busy} onClick={() => void perform(actions.onToggleEnabled)}
            className="rounded-panel border border-[var(--border)] bg-[var(--glass-bg-faint)] px-3 py-1.5 text-ui font-semibold text-[var(--mode-accent)] disabled:opacity-50">
            {enabled ? "Disable" : "Enable"}
          </button>
          <button type="button" disabled={busy}
            onClick={() => confirmingReset ? void perform(actions.onReset) : setConfirmingReset(true)}
            onBlur={() => setConfirmingReset(false)}
            className="inline-flex items-center gap-1.5 rounded-panel border px-3 py-1.5 text-ui font-semibold disabled:opacity-50"
            style={{ borderColor: confirmingReset ? "var(--status-red)" : "var(--border)", color: confirmingReset ? "var(--status-red)" : "var(--text-secondary)" }}>
            <RotateCcw size={11} /> {confirmingReset ? "Confirm Reset" : "Reset"}
          </button>
        </div>
      )}
      <p className="text-ui text-[var(--text-muted)]">Reset removes this model's saved parser profile and observations.</p>
    </div>
  );
}
const Metric = defineComponent({
  name: "ProfileMetric",
  description: "One observed parser metric with a plain-language explanation.",
  props: z.object({ label: z.string(), value: z.string(), note: z.string() }),
  component: ({ props }) => (
    <div className="min-w-0 rounded-panel bg-[var(--glass-bg-faint)] p-3">
      <div className="text-ui text-[var(--text-secondary)]">{props.label}</div>
      <div className="mt-1 text-title font-semibold text-[var(--text-primary)]">{props.value}</div>
      <div className="mt-1 text-meta text-[var(--text-muted)]">{props.note}</div>
    </div>
  ),
});

const Pattern = defineComponent({
  name: "ProfilePattern",
  description: "A parser observation, its evidence, and whether it changes parsing.",
  props: z.object({
    title: z.string(),
    description: z.string(),
    rawValue: z.string(),
    state: z.string(),
    observations: z.number(),
    requests: z.number(),
    conflicts: z.number(),
    effect: z.string(),
  }),
  component: ({ props }) => {
    const [expanded, setExpanded] = useState(false);
    return (
      <div className="rounded-panel border border-[var(--glass-border)] bg-[var(--bg-base)] p-4">
        <div className="flex items-start gap-2">
          <Info size={16} className="mt-0.5 shrink-0 text-[var(--text-secondary)]" />
          <div className="min-w-0 flex-1">
            <div className="text-subhead font-semibold text-[var(--text-primary)]">{props.title}</div>
            <p className="mt-2 text-body text-[var(--text-secondary)]">{props.description}</p>
          </div>
        </div>
        <div className="mt-3 flex flex-wrap items-center justify-between gap-2 border-t border-[var(--glass-border)] pt-3">
          <span className="text-ui font-semibold text-[var(--text-primary)]">Does this change parsing?</span>
          <span className="text-ui text-[var(--text-secondary)]">{props.effect}</span>
        </div>
        <button
          type="button"
          aria-expanded={expanded}
          onClick={() => setExpanded((open) => !open)}
          className="mt-3 flex items-center gap-1.5 text-ui text-[var(--mode-accent)]"
        >
          {expanded ? "Hide evidence" : "View evidence"}
          {expanded ? <ChevronUp size={13} /> : <ChevronDown size={13} />}
        </button>
        {expanded && (
          <dl className="mt-2 grid grid-cols-2 gap-x-4 gap-y-2 rounded-panel bg-[var(--glass-bg-faint)] p-3 text-ui sm:grid-cols-4">
            <div><dt className="text-[var(--text-muted)]">Observations</dt><dd>{props.observations}</dd></div>
            <div><dt className="text-[var(--text-muted)]">Requests</dt><dd>{props.requests}</dd></div>
            <div><dt className="text-[var(--text-muted)]">Conflicts recorded</dt><dd>{props.conflicts}</dd></div>
            <div><dt className="text-[var(--text-muted)]">Internal state</dt><dd>{props.state}</dd></div>
            <div className="col-span-full break-all"><dt className="text-[var(--text-muted)]">Recorded value</dt><dd className="mono">{props.rawValue}</dd></div>
          </dl>
        )}
      </div>
    );
  },
});

const Count = defineComponent({
  name: "ProfileObservationCount",
  description: "Number of times an observation category occurred.",
  props: z.object({ name: z.string(), count: z.number() }),
  component: ({ props }) => (
    <div className="flex justify-between gap-3 border-b border-[var(--glass-border)] py-2 text-ui last:border-b-0">
      <span className="text-[var(--text-secondary)]">{props.name}</span>
      <span className="font-semibold tabular-nums text-[var(--text-primary)]">{props.count}</span>
    </div>
  ),
});

const Dashboard = defineComponent({
  name: "ProfileDashboard",
  description: "An interactive explanation of a model's actual parser profile.",
  props: z.object({
    model: z.string(),
    identity: z.string(),
    enabled: z.boolean(),
    metrics: z.array(Metric.ref),
    patterns: z.array(Pattern.ref),
    observations: z.array(Count.ref),
    repairs: z.array(Count.ref),
    malformed: z.array(Count.ref),
    lastUpdated: z.string(),
    appliedCount: z.number(),
  }),
  component: ({ props, renderNode }) => {
    const [tab, setTab] = useState<"overview" | "observations" | "controls">("overview");
    const tabLabels = [
      ["overview", "Overview"],
      ["observations", "Observations"],
      ["controls", "Controls"],
    ] as const;

    return (
      <div className="flex flex-col gap-4">
        <div className="rounded-panel bg-[var(--glass-bg-faint)] p-4">
          <div className="flex items-center gap-2 text-subhead font-semibold text-[var(--text-primary)]">
            <Info size={16} /> What does this feature do?
          </div>
          <p className="mt-2 text-body text-[var(--text-secondary)]">
            Code Dweller observes how a model formats its responses and tool calls. Some learned patterns
            can help its parser understand future responses.
          </p>
          <p className="mt-2 text-ui text-[var(--text-muted)]">
            It does not retrain or change the model. Repeated observations do not prove that parsing has improved.
          </p>
        </div>
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="min-w-0 flex-1">
            <div className="break-words text-title font-semibold text-[var(--text-primary)]">{props.model}</div>
            <div className="mt-1 break-all text-ui text-[var(--text-muted)]">{props.identity}</div>
          </div>
          <span className="flex items-center gap-1.5 text-ui font-semibold text-[var(--text-primary)]">
            {props.enabled ? <CheckCircle2 size={15} className="text-[var(--status-green)]" /> : <Eye size={15} />}
            {props.enabled ? "Profile enabled" : "Profile disabled"}
          </span>
        </div>
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">{renderNode(props.metrics)}</div>
        <div role="tablist" aria-label="Parser profile information" className="grid grid-cols-3 gap-1 rounded-panel bg-[var(--glass-bg-faint)] p-1">
          {tabLabels.map(([value, label]) => (
            <button
              key={value}
              id={`parser-openui-tab-${value}`}
              role="tab"
              type="button"
              aria-selected={tab === value}
              aria-controls="parser-openui-tab-content"
              onClick={() => setTab(value)}
              className={`rounded-panel px-2 py-2 text-ui font-semibold ${tab === value ? "bg-[var(--bg-base)] text-[var(--text-primary)]" : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"}`}
            >
              {label}
            </button>
          ))}
        </div>
        <div id="parser-openui-tab-content" role="tabpanel" aria-labelledby={`parser-openui-tab-${tab}`}>
          {tab === "overview" && (
            <div className="flex flex-col gap-3">
              <div className="text-subhead font-semibold">What has Code Dweller observed?</div>
              {props.patterns.length ? (
                <div className="flex flex-col gap-3">{renderNode(props.patterns)}</div>
              ) : (
                <p className="text-body text-[var(--text-secondary)]">No recurring parser patterns have been recorded for this model.</p>
              )}
              <div className="rounded-panel bg-[var(--glass-bg-faint)] p-4">
                <div className="flex items-center gap-2 font-semibold"><FlaskConical size={16} /> Is it working better?</div>
                <p className="mt-2 text-body text-[var(--text-secondary)]">
                  Not established. No baseline-versus-profile effectiveness test is available. Promotion is not a measured success rate.
                </p>
              </div>
            </div>
          )}
          {tab === "observations" && (
            <div className="flex flex-col gap-3">
              <div className="text-subhead font-semibold">What has been recorded?</div>
              {props.observations.length ? (
                <div className="rounded-panel border border-[var(--glass-border)] p-3">{renderNode(props.observations)}</div>
              ) : <p className="text-body text-[var(--text-secondary)]">No observation counts recorded.</p>}
              {props.repairs.length > 0 && <div className="rounded-panel border border-[var(--glass-border)] p-3">
                <div className="mb-2 font-semibold">Repair patterns</div>{renderNode(props.repairs)}
              </div>}
              {props.malformed.length > 0 && <div className="rounded-panel border border-[var(--glass-border)] p-3">
                <div className="mb-2 font-semibold">Malformed patterns</div>{renderNode(props.malformed)}
              </div>}
              <p className="text-ui text-[var(--text-muted)]">Updated: {props.lastUpdated}. Counts describe recorded events, not successful corrections.</p>
            </div>
          )}
          {tab === "controls" && (
            <ProfileControls enabled={props.enabled} appliedCount={props.appliedCount} />
          )}
        </div>
      </div>
    );
  },
});

const profileLibrary = createLibrary({
  root: "ProfileDashboard",
  components: [Dashboard, Metric, Pattern, Count],
});

const OBS_LABELS: Record<string, string> = {
  tool_call_shape_seen: "Tool-call format seen",
  reasoning_tag_seen: "Reasoning tag seen",
  qualified_reasoning_applied: "Qualified reasoning adjustment applied",
  provider_reasoning_field_seen: "Provider reasoning field seen",
  tool_call_repair_applied: "Tool call repaired",
  malformed_tool_call_seen: "Malformed tool call",
  structured_correction_requested: "Correction requested",
  structured_correction_succeeded: "Correction succeeded",
  structured_correction_exhausted: "Correction exhausted",
  runtime_normalized: "Runtime normalized",
  unterminated_reasoning_tag: "Unterminated reasoning tag",
  ToolCallShapeSeen: "Tool-call format seen",
  ReasoningTagSeen: "Reasoning tag seen",
  ProviderReasoningFieldSeen: "Provider reasoning field seen",
  ToolCallRepairApplied: "Tool call repaired",
  MalformedToolCallSeen: "Malformed tool call",
  StructuredCorrectionRequested: "Correction requested",
  StructuredCorrectionSucceeded: "Correction succeeded",
  StructuredCorrectionExhausted: "Correction exhausted",
  RuntimeNormalized: "Runtime normalized",
  UnterminatedReasoningTag: "Unterminated reasoning tag",
};

function displayName(profile: ParserProfile): string {
  if (profile.modelName?.trim()) return profile.modelName.trim();
  return profile.modelId.split(/[\\/]/).pop()?.replace(/\.gguf$/i, "") ?? profile.modelId;
}

type HintRow = {
  title: string;
  description: string;
  rawValue: string;
  state: string;
  observations: number;
  requests: number;
  conflicts: number;
  effect: string;
};

function hintRow(hint: ParserNamedHint | ParserReasoningTagHint, kind: "tool" | "reasoning" | "provider", enabled: boolean): HintRow {
  const rawValue = "value" in hint ? hint.value : `${hint.open}…${hint.close}`;
  const isNative = kind === "tool" && rawValue === "ProviderNative";
  return {
    title: isNative ? "This model uses standard tool calls" : kind === "tool" ? "Tool-call format: " + rawValue : kind === "reasoning" ? "Reasoning tag pattern" : "Provider reasoning field",
    description: isNative
      ? "Code Dweller has received tool requests in the provider's native format. This is a recorded observation, not a parser fix."
      : kind === "tool"
        ? "Code Dweller recorded this tool-call format. These hints currently do not change the parser."
        : kind === "reasoning"
          ? "Code Dweller recorded a reasoning-tag pattern that may help distinguish reasoning from visible output."
          : "Code Dweller recorded the provider's reasoning field. This hint is not presently consumed by the parser.",
    rawValue,
    state: hint.state,
    observations: hint.count,
    requests: hint.distinctRequestCount,
    conflicts: hint.contradictionCount,
    effect: kind === "reasoning" && enabled && hint.state === "promoted" ? "Eligible reasoning hint" : "Observation only",
  };
}

// JSON string values and number literals are valid OpenUI Lang arguments.
// The response is constructed exclusively from the current MCC profile data;
// no LLM, network service or model-generated tool action is involved.
export function buildParserProfileOpenUI(profile: ParserProfile): string {
  const lines: string[] = [];
  const q = (value: string) => JSON.stringify(value);
  const counts = Object.entries(profile.observationCounts).filter(([, n]) => n > 0);
  const total = counts.reduce((sum, [, n]) => sum + n, 0);
  const hints = [
    ...profile.toolCallShapeHints.map((h) => hintRow(h, "tool", profile.enabled)),
    ...profile.preferredReasoningTags.map((h) => hintRow(h, "reasoning", profile.enabled)),
    ...profile.providerReasoningFields.map((h) => hintRow(h, "provider", profile.enabled)),
  ];
  const requestLowerBound = Math.max(0, ...hints.map((h) => h.requests));
  const appliedCount = profile.enabled && profile.replay?.active ? profile.preferredReasoningTags.filter((hint) => hint.state === "promoted").length : 0;
  const add = (prefix: string, expr: string) => {
    const name = `${prefix}${lines.length}`;
    lines.push(`${name} = ${expr}`);
    return name;
  };
  const metrics = [
    add("metric", `ProfileMetric("Observations", ${q(String(total))}, ${q(requestLowerBound > 0 ? `At least ${requestLowerBound} requests` : "Recorded events")})`),
    add("metric", `ProfileMetric("Eligible adjustments", ${q(String(appliedCount))}, "Promoted reasoning hints")`),
    add("metric", profile.replay
      ? `ProfileMetric("Reviewed replay", ${q(`${profile.replay.baselinePassed}/${profile.replay.caseCount} → ${profile.replay.candidatePassed}/${profile.replay.caseCount}`)}, ${q(`${profile.replay.improvements} improvements; ${profile.replay.regressions} regressions; ${profile.replay.toolChanges} tool changes`)})`
      : 'ProfileMetric("Measured benefit", "Unknown", "Not tested")'),
  ];
  const patterns = hints.map((h) => add("pattern", `ProfilePattern(${q(h.title)}, ${q(h.description)}, ${q(h.rawValue)}, ${q(h.state)}, ${h.observations}, ${h.requests}, ${h.conflicts}, ${q(h.effect)})`));
  const countLines = (entries: Array<[string, number]>, prefix: string) => entries.map(([name, n]) => add(prefix, `ProfileObservationCount(${q(name)}, ${n})`));
  const observations = countLines(counts.map(([k, n]) => [OBS_LABELS[k] ?? k, n]), "observation");
  const repairs = countLines(Object.entries(profile.repairPatternCounts).filter(([, n]) => n > 0), "repair");
  const malformed = countLines(Object.entries(profile.malformedPatternCounts).filter(([, n]) => n > 0), "malformed");
  const refs = (items: string[]) => `[${items.join(", ")}]`;
  lines.unshift(`root = ProfileDashboard(${q(displayName(profile))}, ${q(`${profile.provider} / ${profile.modelId}`)}, ${profile.enabled}, ${refs(metrics)}, ${refs(patterns)}, ${refs(observations)}, ${refs(repairs)}, ${refs(malformed)}, ${q(profile.updatedAt)}, ${appliedCount})`);
  return lines.join("\n");
}

export function ParserProfilesOpenUIPreview({ profile, onToggleEnabled, onReset }: { profile: ParserProfile } & Partial<ProfileActions>) {
  const response = useMemo(() => buildParserProfileOpenUI(profile), [profile]);
  return (
    <div className="rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--bg-base)] p-4 text-[var(--text-primary)]">
      <p className="mb-4 text-body text-[var(--text-secondary)]">Understand how this model formats responses and what Code Dweller has actually learned.</p>
      {profile.replay && <div className="mb-4 rounded-panel border border-[var(--glass-border)] p-3 text-body">
        <div className="font-semibold">{profile.replay.active && profile.enabled ? "Qualified and eligible" : profile.replay.qualified ? "Qualified previously; not active" : "Rejected"}</div>
        <p>{profile.replay.reason}</p>
        <p>Reviewed cases: {profile.replay.baselinePassed}/{profile.replay.caseCount} baseline, {profile.replay.candidatePassed}/{profile.replay.caseCount} candidate. Live applications: {profile.replay.liveApplications ?? 0} (not a live accuracy measurement).</p>
        {profile.replay.failedCases.length > 0 && <p>Failed case IDs: {profile.replay.failedCases.join(", ")}</p>}
        <p className="break-all text-meta text-[var(--text-muted)]">Corpus SHA-256: {profile.replay.corpusSha256}</p>
      </div>}
      <ProfileActionsContext.Provider value={onToggleEnabled && onReset ? { onToggleEnabled, onReset } : null}>
        <Renderer key={profile.profileKey} library={profileLibrary} response={response} isStreaming={false} />
      </ProfileActionsContext.Provider>
    </div>
  );
}
