import { useEffect, useMemo, useRef, useState, type MouseEvent as ReactMouseEvent } from "react";
import { Renderer, createLibrary, defineComponent, reactive, useStateField, type ActionEvent } from "@openuidev/react-lang";
import { createParser } from "@openuidev/lang-core";
import { ThemeProvider } from "@openuidev/react-ui";
import { openuiChatLibrary, openuiChatPromptOptions, openuiLibrary, openuiPromptOptions } from "@openuidev/react-ui/genui-lib";
import { z } from "zod/v4";
import { ChatMessageMarkdown } from "./ChatMessageMarkdown";
import { GeoMap } from "./CavemanGeoMap";
import { CavemanBrowserContext } from "./CavemanBrowserContext";
import { SharedImageViewer, type ViewedImage } from "./SharedImageViewer";
import { CavemanCodeBlock } from "./CavemanCodeBlock";
import { CavemanOpenUIMarkDownRenderer, CavemanOpenUITextContent } from "./CavemanOpenUIMarkdown";
import { cavemanOpenUITypography } from "../../lib/cavemanOpenUITypography";
import { createOpenUIToolProvider } from "../../lib/openuiToolAdapter";
import { createInferenceRequestId } from "../../ipc/inference";
import { useInferenceStreamStore } from "../../stores/inferenceStreamStore";
import {
  findOpenUIFailures, normalizeOpenUIOptionalText, openUIFingerprint, OPENUI_REPAIR_STATE_KEY,
  repairPrompt, repairResponseText, replaceOpenUIStatement, validateOpenUIRepair,
  type OpenUIRepairRecord,
} from "../../lib/cavemanOpenUIRepair";

// Generated UI tools, when available, use the same classified and permissioned
// host execution command as the rest of Code Dweller.
const Fact = defineComponent({
  name: "Fact",
  description: "A concise metric, number, or short fact with a label and supporting context.",
  props: z.object({ label: z.string(), value: z.string(), detail: z.string() }),
  component: ({ props }) => (
    <div className="rounded-panel border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] p-3">
      <div className="text-ui text-[var(--text-secondary)]">{props.label}</div>
      <div className="mt-1 text-title font-semibold text-[var(--text-primary)]">{props.value}</div>
      <div className="mt-1 text-ui text-[var(--text-muted)]">{props.detail}</div>
    </div>
  ),
});

const Explanation = defineComponent({
  name: "Explanation",
  description: "A section heading followed by a short plain-language explanation.",
  props: z.object({ heading: z.string(), body: z.string() }),
  component: ({ props }) => (
    <section className="min-w-0">
      <h4 className="text-subhead font-semibold text-[var(--text-primary)]">{props.heading}</h4>
      <p className="mt-1 whitespace-pre-wrap text-body text-[var(--text-secondary)]">{props.body}</p>
    </section>
  ),
});

const Options = defineComponent({
  name: "Options",
  description: "A choice control. Bind value to an OpenUI $variable so choosing an option also changes conditional or computed content elsewhere in the same UI.",
  props: z.object({
    label: z.string(),
    options: z.array(z.string()).min(2).max(8),
    initial: z.number().int(),
    value: reactive(z.string().optional()),
  }),
  component: ({ props }) => {
    const field = useStateField(props.label, props.value);
    const defaultIndex = Math.max(0, Math.min(props.options.length - 1, props.initial));
    const selectedValue = typeof field.value === "string" ? field.value : props.options[defaultIndex];
    return (
      <section className="rounded-panel border border-[var(--glass-border)] p-3">
        <div className="mb-2 text-ui font-semibold text-[var(--text-primary)]">{props.label}</div>
        <div className="flex flex-wrap gap-2">
          {props.options.map((option, index) => (
            <button key={index} type="button" aria-pressed={selectedValue === option}
              onClick={() => field.setValue(option)}
              className={`rounded-panel border px-3 py-1.5 text-ui ${selectedValue === option
                ? "border-[var(--mode-accent)] bg-[var(--glass-bg-faint)] text-[var(--text-primary)]"
                : "border-[var(--glass-border)] text-[var(--text-secondary)]"}`}>
              {option}
            </button>
          ))}
        </div>
        <div className="mt-2 text-ui text-[var(--text-secondary)]">Selected: {selectedValue}</div>
      </section>
    );
  },
});

const Range = defineComponent({
  name: "Range",
  description: "A slider that adjusts a local numeric value, without invoking a tool or model.",
  props: z.object({
    label: z.string(), min: z.number(), max: z.number(), step: z.number().positive(), initial: z.number(), unit: z.string(),
    value: reactive(z.number().optional()),
  }),
  component: ({ props }) => {
    const field = useStateField(props.label, props.value);
    const value = Math.max(props.min, Math.min(props.max,
      typeof field.value === "number" ? field.value : props.initial));
    return (
      <section className="rounded-panel border border-[var(--glass-border)] p-3">
        <div className="mb-2 flex justify-between gap-3 text-ui">
          <label className="font-semibold text-[var(--text-primary)]">{props.label}</label>
          <span className="tabular-nums text-[var(--text-secondary)]">{value} {props.unit}</span>
        </div>
        <input aria-label={props.label} type="range" className="w-full accent-[var(--mode-accent)]"
          min={props.min} max={props.max} step={props.step} value={value}
          onChange={(event) => field.setValue(Number(event.currentTarget.value))} />
      </section>
    );
  },
});

const Compare = defineComponent({
  name: "Compare",
  description: "Compare two or more alternatives, each with a name and a short description.",
  props: z.object({ heading: z.string(), names: z.array(z.string()).min(2).max(6), details: z.array(z.string()).min(2).max(6) }),
  component: ({ props }) => (
    <section className="min-w-0">
      <h4 className="mb-2 text-subhead font-semibold">{props.heading}</h4>
      <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
        {props.names.map((name, index) => (
          <div key={index} className="rounded-panel border border-[var(--glass-border)] p-3">
            <div className="text-ui font-semibold">{name}</div>
            <p className="mt-1 text-ui text-[var(--text-secondary)]">{props.details[index] ?? ""}</p>
          </div>
        ))}
      </div>
    </section>
  ),
});

const Board = defineComponent({
  name: "Board",
  description: "The single root of an interactive answer, containing any combination and order of explanations, facts, comparisons, choices, and sliders.",
  props: z.object({
    title: z.string(),
    description: z.string(),
    items: z.array(z.union([Fact.ref, Explanation.ref, Options.ref, Range.ref, Compare.ref, GeoMap.ref])).min(1).max(12),
  }),
  component: ({ props, renderNode }) => (
    <div className="flex min-w-0 flex-col gap-3 rounded-panel border border-[var(--glass-border)] bg-[var(--bg-base)] p-4">
      <div className="text-title font-semibold">{props.title}</div>
      <p className="text-body text-[var(--text-secondary)]">{props.description}</p>
      {renderNode(props.items)}
    </div>
  ),
});

export const cavemanOpenUILibrary = createLibrary({
  root: "Board",
  components: [Board, Fact, Explanation, Options, Range, Compare, GeoMap],
});

// Replace the vendor's Prism code surface with the same Shiki-powered code
// surface as chat. Preserve its exact CodeBlock(language, codeString) schema
// so saved programs and the vendor's prompts remain compatible.
const CodeBlock = defineComponent({
  name: "CodeBlock",
  description: "Syntax-highlighted code block with word wrap and expandable viewer.",
  props: z.object({ language: z.string(), codeString: z.string() }),
  component: ({ props }) => <CavemanCodeBlock language={props.language} codeString={props.codeString} />,
});

// TextContent and MarkDownRenderer can also contain fenced code. Delegate
// ordinary text to the vendor's own Markdown renderer (including citations and
// math), replacing only complete top-level code fences with shared code blocks.
const TextContent = defineComponent({
  name: "TextContent",
  props: z.object({
    text: z.string(),
    size: z.enum(["small", "default", "large", "small-heavy", "large-heavy"]).optional(),
  }),
  description: 'Text block. Supports markdown. Optional size: "small" | "default" | "large" | "small-heavy" | "large-heavy".',
  component: ({ props }) => <CavemanOpenUITextContent text={props.text} size={props.size} />,
});
const MarkDownRenderer = defineComponent({
  name: "MarkDownRenderer",
  props: z.object({
    textMarkdown: z.string(),
    variant: z.enum(["clear", "card", "sunk"]).optional(),
  }),
  description: "Renders markdown text with optional container variant.",
  component: ({ props }) => <CavemanOpenUIMarkDownRenderer
    textMarkdown={props.textMarkdown} variant={props.variant} />,
});

// Extend the official OpenUI component libraries without modifying vendor packages.
// The map is a normal model-authored child of Stack/Card or the legacy Board.
const cavemanStackMapLibrary = openuiLibrary.extend({
  // Stack.children accepts any registered component; Card.children is a closed union.
  components: {
    add: [{ component: GeoMap, slots: ["Card.children"] }],
    override: [CodeBlock, TextContent, MarkDownRenderer],
  },
});
const cavemanCardMapLibrary = openuiChatLibrary.extend({
  components: {
    add: [{ component: GeoMap, slots: ["Card.children"] }],
    override: [CodeBlock, TextContent, MarkDownRenderer],
  },
});

// Reuse the vendor's conversational Card rules without
// duplicating its component signatures (already available via the Stack
// library's shared component vocabulary). Keep the vendor text unmodified.
export const cavemanCardCompositionGuidance = [
  "## Official OpenUI conversational Card guidance",
  "The following vendor rules apply to Card output when OpenUI Card is chosen. The existing Markdown and Stack options remain available.",
  "### Official Card rules",
  ...(openuiChatPromptOptions.additionalRules ?? []),
].join("\n\n");

export const cavemanOpenUIPrompt = (
  // The official library's default preamble *forces* every answer to be
  // OpenUI. Override it: choosing a response format belongs to the model.
  // Keep the vendor's complete component vocabulary and operating rules.
  cavemanStackMapLibrary.prompt({
    ...openuiPromptOptions,
    examples: [],
    preamble: [
      "For exploratory planning, offer a useful starting proposal with clearly stated assumptions, then collect the most important preferences through appropriate interactive controls. Ask questions first when missing information prevents a useful proposal. Keep related descriptions and visuals together when that makes the content easier to follow.",
      "Use OpenUI proactively to produce answers that are easier to understand and more visually engaging. Treat substantive answers as small, purpose-built editorial pages for the user's question: direct, informative, and thoughtfully composed. Visual presentation is part of answering, not an optional extra the user must request.",
      "For substantive explanations, analyses, recommendations, and plans, compose the written content and visual elements together as one coherent answer. OpenUI is for presenting structured text as well as charts, maps, imagery, and controls. Do not automatically assign prose to ordinary Markdown and reserve OpenUI for media. Use registered text and layout components when they give the content clearer hierarchy, grouping, or reading rhythm; use ordinary Markdown where it serves the composition better. Neither format is the mandatory backbone.",
      "Choose presentation locally according to the content's role: CardHeader can establish a title and subtitle, Steps can organize a genuine sequence with explanatory descriptions, and TextContent can carry natural prose and selective Markdown emphasis within a composed section. Steps automatically numbers its items. Use descriptive StepsItem titles without numeric prefixes; do not duplicate numbering supplied by a component. These are semantic choices, not a required template or component checklist. Preserve useful explanation, specificity, and conversational fluency; do not reduce prose to terse labels or repetitive cards. Adding a map, chart, or gallery does not by itself complete the answer's visual composition.",
      "Markdown support is field-specific, not universal across OpenUI string props. TextContent.text and Callout.description render Markdown links; Callout.title and both TextCallout.title and TextCallout.description render plain text. Do not put Markdown links, emphasis markers, or HTML into those plain-text fields. Keep TextCallout copy plain and put its source links in an adjacent TextContent, or use Callout when a description needs inline Markdown links. Do not remove a needed citation to fit a component; move it to a supported field.",
      "Present explanatory content with an editorial rather than spreadsheet-like treatment. Use clear typography, breathing room, selective emphasis, and purposeful grouping. Choose structured lists, composed sections, cards, or lightweight tabular layouts according to the relationships in the content; do not default to a Markdown table merely because information can be arranged into two columns. Tables remain appropriate when alignment materially improves comparison or lookup. Where the available components permit, prefer restrained separators over dense cell grids and unnecessary enclosing borders. Preserve inline-code styling when referring to literal component names, code, or syntax.",
      "Lead with the answer or recommendation, then organize supporting information into a clear visual hierarchy. Distinguish the recommendation, key facts, section headings, supporting descriptions, and qualifications through purposeful grouping, spacing, and selective emphasis. Make essential facts easy to scan. Choose a dominant visual when useful and balance it with concise supporting text. Maintain this editorial hierarchy whether using Markdown, OpenUI, or both: mixed-format output must still feel deliberately composed, not like an ordinary chatbot answer with one widget inserted. Avoid dense openings, indiscriminate bolding, repetitive cards, and paragraphs wrapped in components without a presentation benefit. Adapt the arrangement to the question rather than following a fixed template.",
      "For quantitative questions about trends, historical performance, distributions, or comparisons, include an appropriate chart. Make it answer the user's actual question, with clear units and relevant time coverage. Headline metrics and tables may support the chart. For qualitative comparisons and recommendations, use tables, grouped cards, imagery, or other components to make meaningful differences easy to evaluate.",
      "For requests involving a route or directions, include GeoMap(title, labels, latitudes, longitudes, connectPoints, optional details) with matching arrays of grounded coordinates. Details, if present, must be a matching array of objects with optional category, rating, imageUrl and websiteUrl fields. Use available, verified place details to make the map informative. GeoMap uses bundled MapLibre with online tiles; straight marker-connecting lines are not walking or driving directions. Do not present a landmark map as turn-by-turn navigation.",
      "For recommendations about visually identifiable subjects—such as destinations, attractions, physical products, art, or architecture—include relevant, sourced photography in the answer itself. Treat obtaining suitable images as part of researching the recommendation, not an optional finishing touch. A map, links to pages containing photos, or thumbnails visible only after expanding a component do not substitute for imagery in the answer. If an initial search returns only text, perform targeted image retrieval rather than treating imagery as unavailable. Likewise, obtain the data or place information needed for useful charts and maps instead of omitting those visuals because the first search returned only prose.",
      "Provide visual coverage for each principal recommended subject: obtain a verified representative image and use it in the corresponding place or item details where supported. Distinguish attractions from logistical waypoints such as entrances and endpoints, which need not have photos. The main answer may showcase a curated subset through a gallery, cards, or another suitable composition; it need not repeat every thumbnail at full size. Do not omit relevant recommendations merely because their images require additional retrieval. Never invent image URLs, ratings, coordinates, or other supporting facts, and never substitute unrelated imagery. If suitable imagery genuinely cannot be retrieved, preserve the recommendation and disclose a material limitation rather than fabricating visual content.",
      "Compose with clear hierarchy, visual balance, purposeful grouping, and integration of prose with visuals while choosing a composition suited to this request. Do not reproduce the same arrangement for every answer. Valid component syntax alone does not constitute a well-designed response.",
      "Compose from the registered components: responsive layouts, charts, tables, imagery, maps, cards, and reactive controls. Choose components for what they help the user understand or accomplish, not to maximize their number. Add controls only when interaction serves the task, and make them meaningfully update dependent content rather than merely highlight a selection.",
      "Use Markdown alone for ordinary conversation, short factual replies, code-focused responses, or tasks where visual structure would add no meaningful value. Do not choose Markdown alone merely because a written explanation would be sufficient or easier to generate. If necessary evidence or assets cannot be obtained, preserve accuracy and explain any material limitation rather than fabricating visual content.",
      "For a standalone UI response, begin with root = Stack(...), then one statement per line, without fences. For an answer mixing prose with UI, place each OpenUI program in a fenced ```openui block at the relevant point in the explanation; Code Dweller renders the block inline. Use the OpenUI component schema below.",
      "Queries and Mutations may call available Code Dweller tools for live data or user-requested actions. Follow the data workflow below: Query for live reads, Mutation for writes triggered by explicit user actions. Do not introduce unnecessary forms or controls into answers that only need to communicate information.",
      "Before returning the answer, check both substance and presentation: is the takeaway immediately clear, does each visual contribute useful information, is the supporting detail scannable, and does the composition fit this particular question? Revise answers that are essentially unedited prose placed inside widgets. Citations must refer to sources present in available tool or file records. Do not fabricate citations or invent URLs."
    ].join("\n"),
    // Preserve source grounding for images as in the vendor rules.
    additionalRules: (openuiPromptOptions.additionalRules ?? []).filter((rule) =>
      !/When asked about data/.test(rule)),
    // The runtime supplies a broker-backed toolProvider; this does NOT grant
    // independent execution authority to model-generated UI.
    bindings: true,
    builtinFunctions: true,
    toolCalls: true,
  })
).replace(
  "## Final Verification\nBefore finishing, walk your output and verify:",
  "## OpenUI Verification (only if you chose a UI)\nFor an OpenUI response, verify:",
).replace(
  "every program must define `root = Stack(...)`",
  "every program must define `root = Stack(...)` or `root = Card(...)`",
) + "\n\n" + cavemanCardCompositionGuidance;

/** Two official full-featured registries, alongside the earlier POC registry so
 * saved Board answers continue to render after upgrading the generation prompt. */
export const richCavemanOpenUILibraries = { Stack: cavemanStackMapLibrary, Card: cavemanCardMapLibrary };
export const cavemanOpenUIChatPrompt = cavemanCardMapLibrary.prompt({ ...openuiChatPromptOptions, examples: [] });

/** Split plain prose from OpenUI Lang, whether fenced or raw. The raw form is
 * OpenUI's native response format; both Luna and Sol emit it without fences.
 * Restrict raw detection to a root Board assignment at the start of a line so
 * incidental mentions of OpenUI syntax do not hijack ordinary prose. */
export function splitCavemanOpenUI(content: string, streaming: boolean) {
  const marker = /^\s*```openui\s*\r?\n/gim;
  const pieces: Array<{ kind: "markdown" | "openui"; content: string; complete: boolean }> = [];
  let last = 0;
  let match: RegExpExecArray | null;
  while ((match = marker.exec(content)) !== null) {
    const start = match.index;
    const openingEnd = marker.lastIndex;
    const close = /^\s*```\s*$/gm;
    close.lastIndex = openingEnd;
    const closing = close.exec(content);
    if (start > last) pieces.push({ kind: "markdown", content: content.slice(last, start), complete: true });
    const code = content.slice(openingEnd, closing ? closing.index : undefined);
    if (code.length > 24000) {
      pieces.push({ kind: "markdown", content: content.slice(start, closing ? close.lastIndex : undefined), complete: true });
    } else {
      pieces.push({ kind: "openui", content: code, complete: !!closing });
    }
    if (!closing) {
      last = content.length;
      break;
    }
    last = close.lastIndex;
    marker.lastIndex = last;
  }
  if (last < content.length) pieces.push({ kind: "markdown", content: content.slice(last), complete: true });
  if (pieces.some((piece) => piece.kind === "openui")) return pieces;

  // Do not reinterpret a model's ordinary fenced code example as a live UI.
  if (/^\s*```/m.test(content)) return pieces;
  const root = /^\s*root\s*=\s*(?:Board|Stack|Card)\s*\(/m.exec(content);
  if (!root) return pieces;
  const start = root.index + root[0].search(/root\s*=/);
  // The parsed program is the remaining model output. Renderer validates it
  // against the registered component library; no executable actions exist.
  return [
    ...(start > 0 ? [{ kind: "markdown" as const, content: content.slice(0, start), complete: true }] : []),
    { kind: "openui" as const, content: content.slice(start), complete: !streaming },
  ];
}

export function CavemanGeneratedOpenUI({ content, streaming, onAction, initialState, onStateChange, sessionId, messageId }: {
  content: string;
  streaming: boolean;
  onAction?: (event: ActionEvent) => void;
  initialState?: Record<string, Record<string, unknown>>;
  onStateChange?: (blockIndex: number, state: Record<string, unknown>) => void;
  sessionId?: string | null;
  messageId?: string;
}) {
  const toolProvider = useMemo(() =>
    sessionId && messageId ? createOpenUIToolProvider(sessionId, messageId) : undefined,
    [sessionId, messageId]);
  const pieces = splitCavemanOpenUI(content, streaming);
  if (!pieces.some((piece) => piece.kind === "openui")) {
    return <ChatMessageMarkdown content={content} streaming={streaming} />;
  }
  return (
    <CavemanBrowserContext.Provider value={sessionId ?? null}>
    <div className="flex min-w-0 flex-col gap-3" data-caveman-generated-openui>
      {pieces.map((piece, index) => piece.kind === "markdown"
        ? <ChatMessageMarkdown key={index} content={piece.content} streaming={streaming && index === pieces.length - 1} />
        : <GeneratedOpenUIBlock key={index} source={piece.content} streaming={streaming && !piece.complete} onAction={onAction}
            initialState={initialState?.[String(index)]}
            onStateChange={onStateChange ? (state) => onStateChange(index, state) : undefined}
            toolProvider={toolProvider} canAutoRepair={Boolean(sessionId && messageId)} />)}
    </div>
    </CavemanBrowserContext.Provider>
  );
}

function GeneratedOpenUIBlock({ source, streaming, onAction, initialState, onStateChange, toolProvider, canAutoRepair }: {
  source: string;
  streaming: boolean;
  onAction?: (event: ActionEvent) => void;
  initialState?: Record<string, unknown>;
  onStateChange?: (state: Record<string, unknown>) => void;
  toolProvider?: ReturnType<typeof createOpenUIToolProvider>;
  canAutoRepair?: boolean;
}) {
  const [expandedGallery, setExpandedGallery] = useState<{ images: ViewedImage[]; index: number } | null>(null);
  const reportedErrors = useRef(new Set<string>());
  const fullLibrary = /^\s*root\s*=\s*Stack\s*\(/m.test(source)
    ? cavemanStackMapLibrary
    : /^\s*root\s*=\s*Card\s*\(/m.test(source)
      ? cavemanCardMapLibrary
      : null;
  const library = fullLibrary ?? cavemanOpenUILibrary;
  // The model emits forward references and unfinished statements token by
  // token. Never replace an already-rendered interface with an unresolved
  // intermediate tree. Preserve the last complete-enough program until the
  // next update resolves; the model's final partial result remains eligible
  // to render valid components.
  const lastUsableSource = useRef<string | null>(null);
  const parser = useMemo(() => createParser(library.toJSONSchema(), library.root), [library]);
  const parsed = useMemo(() => parser.parse(normalizeOpenUIOptionalText(source, library)), [parser, source, library]);
  if (parsed.root && (!streaming || (parsed.meta.unresolved.length === 0 && !parsed.meta.incomplete))) {
    lastUsableSource.current = source;
  }
  const displaySource = lastUsableSource.current;
  const fingerprint = openUIFingerprint(source);
  const storedRecord = initialState?.[OPENUI_REPAIR_STATE_KEY] as OpenUIRepairRecord | undefined;
  const [localRecord, setLocalRecord] = useState<OpenUIRepairRecord | undefined>();
  const record = localRecord?.fingerprint === fingerprint
    ? localRecord
    : storedRecord?.fingerprint === fingerprint ? storedRecord : undefined;
  const repairRecordRef = useRef<OpenUIRepairRecord | undefined>(record);
  repairRecordRef.current = record;
  const repairedSource = record?.status === "repaired" ? record.replacement : undefined;
  const failures = useMemo(
    () => streaming ? [] : findOpenUIFailures(repairedSource ?? source, library),
    [source, repairedSource, library, streaming],
  );
  const persistRepair = (next: OpenUIRepairRecord) => {
    repairRecordRef.current = next;
    setLocalRecord(next);
    onStateChange?.({ ...(initialState ?? {}), [OPENUI_REPAIR_STATE_KEY]: next });
  };
  // One model repair request per completed invalid OpenUI block. Persist the
  // attempt first: reopening a session must not repeatedly bill/loop on the
  // same malformed component. No tools, host chat turn or recursive repair.
  useEffect(() => {
    if (streaming || !canAutoRepair || !onStateChange || record ||
        !failures.length || source.length > 16_000) return;
    const failure = failures[0];
    const attempted: OpenUIRepairRecord = { fingerprint, status: "attempted", statementId: failure.statementId };
    persistRepair(attempted);
    let disposed = false;
    void useInferenceStreamStore.getState().startStream(
      repairPrompt(source, failure),
      // Keep the tools schema present and cache-stable. toolChoice suppresses
      // calling tools for THIS isolated background request only; it never
      // toggles the session's configured tools off and back on.
      { background: true, toolChoice: "none", maxTokens: 1250, temperature: 0.1, suppressThinking: true },
      createInferenceRequestId("openui-repair"),
    ).then((run) => {
      if (disposed) return;
      const fixed = run.status === "done" && run.done?.finishReason !== "length"
        ? validateOpenUIRepair(source, failure, repairResponseText(run), library) : null;
      persistRepair(fixed && fixed.length <= 12_000
        ? { ...attempted, status: "repaired", replacement: fixed }
        : { ...attempted, status: "failed" });
    }).catch((error) => {
      console.warn("[Caveman OpenUI] One-shot component repair failed:", error);
      if (!disposed) persistRepair({ ...attempted, status: "failed" });
    });
    return () => { disposed = true; };
    // A persisted attempt marker is the deliberate one-shot boundary.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [source, streaming, canAutoRepair, fingerprint, failures.length]);

  // Invalid assignments become visible in-place callouts, rather than silently
  // vanishing. Sibling components keep their original data and interactivity.
  let renderedSource = normalizeOpenUIOptionalText(repairedSource ?? displaySource ?? "", library);
  let fallbackReplacementFailed = false;
  if (!streaming) {
    for (const failure of failures) {
      const title = failure.component === "GeoMap" ? "Map couldn't be rendered" : "Component couldn't be rendered";
      const detail = "Generated component data is invalid. The rest of the answer remains available.";
      const fallback = fullLibrary
        ? `${failure.statementId} = Callout("warning", ${JSON.stringify(title)}, ${JSON.stringify(detail)})`
        : `${failure.statementId} = Explanation(${JSON.stringify(title)}, ${JSON.stringify(detail)})`;
      const next = replaceOpenUIStatement(renderedSource, failure.statementId, fallback);
      if (next) renderedSource = next;
      else fallbackReplacementFailed = true;
    }
  }
  // Reserved repair metadata must not become a model-authored control value.
  const rendererState = useMemo(() => initialState
    ? Object.fromEntries(Object.entries(initialState).filter(([key]) => key !== OPENUI_REPAIR_STATE_KEY))
    : undefined, [initialState]);
  const renderer = (
    <Renderer library={library} response={renderedSource} isStreaming={streaming}
      onAction={onAction}
      initialState={rendererState}
      onStateUpdate={onStateChange ? (values) => onStateChange({
        ...values,
        ...(repairRecordRef.current ? { [OPENUI_REPAIR_STATE_KEY]: repairRecordRef.current } : {}),
      }) : undefined}
      toolProvider={toolProvider}
      onError={(errors) => {
        // Models may generate partially invalid UI. Keep valid components visible,
        // but never leak parser/schema diagnostics into the conversation.
        for (const error of errors) {
          if (error.severity === "warning" || reportedErrors.current.has(error.message)) continue;
          reportedErrors.current.add(error.message);
          console.warn("[Caveman OpenUI] Invalid model-generated component:", error.message);
        }
      }} />
  );
  const onLinkClickCapture = (event: ReactMouseEvent<HTMLDivElement>) => {
    const target = event.target as Element;
    const image = target.closest?.("img") as HTMLImageElement | null;
    if (image?.tagName?.toLowerCase() === "img" && !image.closest?.("[data-caveman-maplibre]")) {
      const images = Array.from(event.currentTarget?.querySelectorAll<HTMLImageElement>("img") ?? [])
        .filter((node) => !node.closest("[data-caveman-maplibre]"))
        .filter((node) => /^(https?:|data:image\/)/i.test(node.currentSrc || node.src))
        .map((node) => ({ src: node.currentSrc || node.src, alt: node.alt }));
      const index = images.findIndex((entry) => entry.src === (image.currentSrc || image.src));
      if (index >= 0) {
        event.preventDefault();
        event.stopPropagation();
        setExpandedGallery({ images, index });
        return;
      }
    }
    if (!onAction) return;
    const anchor = (event.target as Element).closest?.("a[href]");
    const url = anchor?.getAttribute("href");
    if (!url || !/^https?:\/\//i.test(url)) return;
    event.preventDefault();
    event.stopPropagation();
    onAction({ type: "open_url", params: { url }, humanFriendlyMessage: "Open " + url });
  };
  return (
    <div data-openui-generated-block onClickCapture={onLinkClickCapture}>
      {renderedSource && fullLibrary
        ? <div className="cd-openui-surface min-w-0" data-openui-full-library>
            <ThemeProvider mode="dark" cssSelector=".cd-openui-surface"
              darkTheme={cavemanOpenUITypography}>{renderer}</ThemeProvider>
          </div>
        : renderedSource ? renderer : null}
      {!streaming && (!parsed.root || fallbackReplacementFailed) && (
        <div data-openui-render-failed role="status"
          className="rounded-lg border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] p-3 text-ui text-[var(--text-secondary)]">
          Interactive component couldn't be rendered. The rest of the answer remains available.
        </div>
      )}
      {(streaming || !renderedSource) && (
        <div data-openui-stream-pending role="status" className="mt-1 text-ui text-[var(--text-muted)]">
          Building interactive interface…
        </div>
      )}
      {expandedGallery && <SharedImageViewer title="Answer images"
        images={expandedGallery.images} initialIndex={expandedGallery.index}
        onClose={() => setExpandedGallery(null)} />}
    </div>
  );
}
