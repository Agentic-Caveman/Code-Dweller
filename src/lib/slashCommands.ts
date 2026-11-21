import { slashCompact } from "../ipc/slash";
import {
  imageGenerationAvailability,
  type ImageGenerationAvailability,
} from "../ipc/imageGeneration";
import type { CompactRunResult } from "../ipc/compact";
import { FAFO_CONFIRMATION_TTL_MS, fafoWarningText } from "./fafoWarning";
import { describeError } from "./describeError";
import type { ExtensionEntry } from "../ipc/extensions";

export type SlashCommandName = string;
export type SlashTransport = "desktop" | "bridge";
export type SlashSideEffectClass =
  | "local"
  | "prompt-expand"
  | "stateful"
  | "permission"
  | "mode"
  | "plan";
export type SlashModelTurn = "never" | "may" | "always";
export type SlashSessionScope = "none" | "session" | "global";
export type SlashAuthRequirement = "none" | "bridge-sender";
export type SlashUiRequirement =
  | "none"
  | "desktop-modal"
  | "composer"
  | "pending-plan"
  | "pending-permission";
export type SlashReplyShape = "assistant-markdown" | "bridge-text";
export type SlashArgumentShape = "none" | "optional-text" | "required-text" | "subcommand" | "skill-and-args";

export interface SlashCommandMetadata {
  id: string;
  aliases: string[];
  argumentShape: SlashArgumentShape;
  transports: SlashTransport[];
  sideEffectClass: SlashSideEffectClass;
  modelTurn: SlashModelTurn;
  sessionScope: SlashSessionScope;
  authRequirement: SlashAuthRequirement;
  uiRequirement: SlashUiRequirement;
  replyShape: SlashReplyShape;
}

export interface SlashCommandDefinition {
  name: string;
  description: string;
  metadata: SlashCommandMetadata;
  /** Rendered in the popup / help in place of `name` when present. */
  displayName?: string;
  /**
   * SLASH-STAGE-001: composer text staged when the entry is selected. Selection
   * never dispatches — it stages the command; submitting the composer runs it.
   * Defaults to `/name` (plus a trailing space when the command takes args).
   */
  fillInput?: string;
  /** Hidden from /help (fill-only variants, dynamic skill entries). */
  hidden?: boolean;
}


export interface SlashSkillEntry {
  /** Package directory name: the stable /skill invocation key. */
  id: string;
  name: string;
  description: string;
  origin: "user" | "generated" | "sandbox" | "plugin" | "builtin";
  confidence?: number | null;
  validationError?: string | null;
  digest?: string;
  registryRevision?: number;
}

export interface SlashPaletteItem {
  key: string;
  group: "Commands" | "Skills";
  id: string;
  name: string;
  description: string;
  source: string;
  availability: "ready" | "disabled" | "invalid";
  argumentHint?: string | null;
  collision: boolean;
  builtin?: SlashCommandDefinition;
  extension?: ExtensionEntry;
}

export interface SlashLoopEntry {
  id: string;
  title: string;
  taskDescription: string | null;
  intervalCount: number;
  intervalUnit: "minutes" | "hours" | "days";
  enabled: boolean;
  nextRunAt: string | null;
}

export interface SlashLoopCreateInput {
  intervalCount: number;
  intervalUnit: "minutes" | "hours" | "days";
  prompt: string;
}

export interface SlashMutationResult {
  ok: boolean;
  reason?: string | null;
}

export type SlashPermissionDecision = "allow" | "session" | "deny";
export type SlashPermissionMode = "ask" | "autonomous" | "fafo";
export type SlashInteractionMode = "caveman" | "agentic" | "code";
export type SlashPlanDecision = "accept" | "reject" | "cancel";

export interface SlashPlanArtifact {
  planId: string;
  status:
    | "awaiting_acceptance"
    | "accepted"
    | "auto_accepted"
    | "verifying_resume"
    | "implementing"
    | "interrupted"
    | "complete"
    | "rejected"
    | "cancelled";
}

export interface SlashPermissionRequest {
  requestId: string;
  sessionId?: string | null;
  taskId?: string | null;
  bridgeConversationId?: string | null;
}

export interface SlashRuntimeEvent {
  phase:
    | "received"
    | "parsed"
    | "metadata_validated"
    | "dispatch_started"
    | "state_changed"
    | "dispatched"
    | "refused";
  transport: SlashTransport;
  input?: string;
  command?: string | null;
  canonicalCommand?: string | null;
  sessionId?: string | null;
  operatorId?: string | null;
  bridgeConversationId?: string | null;
  allowed?: boolean;
  outcome?: string | null;
  reason?: string | null;
  metadata?: Record<string, unknown> | null;
}

export interface SlashCommandContext {
  transport?: SlashTransport;
  sessionId?: string | null;
  operatorId?: string | null;
  bridgeConversationId?: string | null;
  bridgeAuthorized?: boolean;

  startNewSession: () => Promise<void>;
  openModelCenter: () => void;
  /** Desktop-only, human-reviewed issue publisher; does not post on open. */
  openIssueComposer?: () => Promise<void>;
  interrupt: (replacementText?: string) => Promise<boolean>;
  /** Durable kill switch, independent of an active renderer request. */
  stopSession?: (target?: string) => Promise<{ sessionId: string; stopped: boolean; cancelledRequests: number; undeliverable: number }>;
  resumeSession?: (target?: string) => Promise<{ sessionId: string; resumed: boolean }>;
  /** Authoritative roster, used to distinguish an exact worker target from
   * instructions after /resume. Never infer worker names from prompt prose. */
  listResumeTargets?: () => Promise<Array<{ id: string; name: string }>>;
  /** Inject text into the running turn without stopping it. */
  steer: (text: string) => Promise<boolean>;
  insertAssistantMessage: (content: string) => string;
  runCompact: (trigger: "manual", directive: string) => Promise<CompactRunResult>;

  getSessionGoal: () => string | null;
  setSessionGoal: (goal: string | null) => Promise<void>;

  listSkills: () => Promise<SlashSkillEntry[]>;
  readSkill?: (id: string) => Promise<{ id: string; name: string; content: string }>;
  sendSkill: (
    skill: { id: string; name: string; content: string },
    args: string,
    visible?: string,
  ) => Promise<void>;
  invokeSkill?: (skill: SlashSkillEntry, args: string, visible?: string) => Promise<void>;
  /** The draft exactly as the user wrote it, when a command was found inside a
   *  sentence rather than at the start. The command still receives clean
   *  arguments, but the transcript keeps the sentence whole — lifting the token
   *  out of the middle of a line rewrote what the user said. */
  visibleMessage?: string;

  createLoop: (input: SlashLoopCreateInput) => Promise<SlashMutationResult>;
  listLoops: () => Promise<SlashLoopEntry[]>;
  stopLoop: (target: string) => Promise<SlashMutationResult>;

  armPlanFirst: () => void;
  getPlanArtifact?: () => SlashPlanArtifact | null;
  respondToPlan?: (decision: SlashPlanDecision, note?: string | null) => Promise<boolean>;

  getPendingPermissions?: () => Promise<SlashPermissionRequest[]> | SlashPermissionRequest[];
  respondToPermission?: (
    requestId: string,
    decision: SlashPermissionDecision,
    context?: string,
  ) => Promise<void>;

  getPermissionMode?: () => Promise<SlashPermissionMode> | SlashPermissionMode;
  setPermissionMode?: (mode: SlashPermissionMode) => Promise<void>;
  getInteractionMode?: () => Promise<SlashInteractionMode> | SlashInteractionMode;
  setInteractionMode?: (mode: SlashInteractionMode) => Promise<void>;
  connectBridgeSession?: (bridge: "discord" | "telegram" | "whatsapp") => Promise<void>;
  getAgentName?: () => string;
  emitRuntimeEvent?: (event: SlashRuntimeEvent) => Promise<void> | void;
}

export interface SlashDispatchResult {
  handled: boolean;
  keepInput: boolean;
  commandName?: string;
  compactTriggered?: boolean;
  /**
   * Some commands are local controls with an inline model request. The
   * composer dispatches the command first, then forwards this exact payload
   * through the normal send path so the request is never swallowed.
   */
  forwardMessage?: string;
}

function meta(
  id: string,
  options: Omit<SlashCommandMetadata, "id" | "aliases"> & { aliases?: string[] },
): SlashCommandMetadata {
  return { id, aliases: options.aliases ?? [], ...options };
}

const desktopAndBridge: SlashTransport[] = ["desktop", "bridge"];
const desktopOnly: SlashTransport[] = ["desktop"];

export const SLASH_COMMANDS: SlashCommandDefinition[] = [
  {
    name: "help",
    description: "List available commands",
    metadata: meta("help", {
      argumentShape: "none",
      transports: desktopAndBridge,
      sideEffectClass: "local",
      modelTurn: "never",
      sessionScope: "none",
      authRequirement: "none",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "new",
    description: "Start a fresh session",
    metadata: meta("new", {
      argumentShape: "none",
      transports: desktopOnly,
      sideEffectClass: "stateful",
      modelTurn: "never",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  ...(["discord", "telegram", "whatsapp"] as const).map((name): SlashCommandDefinition => ({
    name,
    description: `Connect ${name === "whatsapp" ? "WhatsApp" : name === "telegram" ? "Telegram" : "Discord"} to this conversation`,
    metadata: meta(name, {
      argumentShape: "none",
      transports: desktopOnly,
      sideEffectClass: "stateful",
      modelTurn: "never",
      sessionScope: "session",
      authRequirement: "none",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  })),
  {
    name: "mode",
    description: "Show or change Caveman, Agentic Caveman, or Code Dweller mode",
    metadata: meta("mode", {
      argumentShape: "subcommand",
      transports: desktopAndBridge,
      sideEffectClass: "mode",
      modelTurn: "never",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "goal",
    description: "Show the session goal",
    metadata: meta("goal", {
      argumentShape: "optional-text",
      transports: desktopAndBridge,
      sideEffectClass: "stateful",
      modelTurn: "may",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "goal-set",
    displayName: "goal [objective]",
    description: "Set an objective the agent cannot end a turn without meeting (/goal clear to remove)",
    fillInput: "/goal ",
    hidden: true,
    metadata: meta("goal-set", {
      aliases: ["goal"],
      argumentShape: "optional-text",
      transports: desktopAndBridge,
      sideEffectClass: "stateful",
      modelTurn: "may",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "skills",
    description: "List available skills",
    metadata: meta("skills", {
      argumentShape: "optional-text",
      transports: desktopAndBridge,
      sideEffectClass: "local",
      modelTurn: "never",
      sessionScope: "none",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "loop",
    description: "List recurring loops",
    metadata: meta("loop", {
      argumentShape: "subcommand",
      transports: desktopAndBridge,
      sideEffectClass: "stateful",
      modelTurn: "never",
      sessionScope: "global",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "loop-set",
    displayName: "loop [interval] [prompt]",
    description: "Run a prompt on a schedule, e.g. /loop 30m check the build",
    fillInput: "/loop ",
    hidden: true,
    metadata: meta("loop-set", {
      aliases: ["loop"],
      argumentShape: "subcommand",
      transports: desktopAndBridge,
      sideEffectClass: "stateful",
      modelTurn: "never",
      sessionScope: "global",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "compact",
    description: "Trigger manual session compaction",
    metadata: meta("compact", {
      argumentShape: "none",
      transports: desktopAndBridge,
      sideEffectClass: "prompt-expand",
      modelTurn: "may",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "compact-with-details",
    displayName: "compact [details]",
    description: "Trigger compaction with details to preserve",
    fillInput: "/compact ",
    hidden: true,
    metadata: meta("compact-with-details", {
      aliases: ["compact"],
      argumentShape: "optional-text",
      transports: desktopAndBridge,
      sideEffectClass: "prompt-expand",
      modelTurn: "may",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "image",
    displayName: "image [prompt]",
    // image-generation spec §5: the disclosure is part of the affordance. A
    // user reasoning "I am running a local model" would otherwise get this
    // wrong, and a prompt is content — it can carry anything they were relying
    // on staying on their machine.
    description: "Generate an image (sends the prompt to ChatGPT; needs a connected subscription)",
    fillInput: "/image ",
    metadata: meta("image", {
      argumentShape: "required-text",
      transports: desktopAndBridge,
      sideEffectClass: "prompt-expand",
      modelTurn: "always",
      sessionScope: "none",
      authRequirement: "bridge-sender",
      uiRequirement: "composer",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "model",
    description: "Open Model Control Center",
    metadata: meta("model", {
      argumentShape: "none",
      transports: desktopOnly,
      sideEffectClass: "local",
      modelTurn: "never",
      sessionScope: "none",
      authRequirement: "none",
      uiRequirement: "desktop-modal",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "publish-issue",
    description: "Review and publish a prepared Code Dweller issue to GitHub",
    metadata: meta("publish-issue", {
      argumentShape: "none",
      transports: desktopOnly,
      sideEffectClass: "local",
      modelTurn: "never",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "desktop-modal",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "plan",
    description: "Plan-first: write a plan for review before implementing (next message)",
    metadata: meta("plan", {
      argumentShape: "optional-text",
      transports: desktopAndBridge,
      sideEffectClass: "plan",
      modelTurn: "never",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "accept-plan",
    description: "Accept the plan currently waiting for review",
    metadata: meta("accept-plan", {
      argumentShape: "none",
      transports: desktopAndBridge,
      sideEffectClass: "plan",
      modelTurn: "never",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "pending-plan",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "request-changes",
    description: "Reject the waiting plan with a required note",
    metadata: meta("request-changes", {
      argumentShape: "required-text",
      transports: desktopAndBridge,
      sideEffectClass: "plan",
      modelTurn: "never",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "pending-plan",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "cancel-plan",
    description: "Cancel the plan currently waiting for review",
    metadata: meta("cancel-plan", {
      argumentShape: "none",
      transports: desktopAndBridge,
      sideEffectClass: "plan",
      modelTurn: "never",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "pending-plan",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "allow",
    description: "Allow the pending permission request once",
    metadata: meta("allow", {
      argumentShape: "none",
      transports: desktopAndBridge,
      sideEffectClass: "permission",
      modelTurn: "never",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "pending-permission",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "allow-session",
    description: "Allow the pending permission request for this session",
    metadata: meta("allow-session", {
      argumentShape: "none",
      transports: desktopAndBridge,
      sideEffectClass: "permission",
      modelTurn: "never",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "pending-permission",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "deny",
    description: "Deny the pending permission request, with optional context",
    metadata: meta("deny", {
      argumentShape: "optional-text",
      transports: desktopAndBridge,
      sideEffectClass: "permission",
      modelTurn: "never",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "pending-permission",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "ask",
    description: "Switch permission mode to Ask",
    metadata: meta("ask", {
      argumentShape: "none",
      transports: desktopAndBridge,
      sideEffectClass: "mode",
      modelTurn: "never",
      sessionScope: "global",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "autonomous",
    description: "Switch permission mode to Autonomous",
    metadata: meta("autonomous", {
      argumentShape: "none",
      transports: desktopAndBridge,
      sideEffectClass: "mode",
      modelTurn: "never",
      sessionScope: "global",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "fafo",
    description: "Show the FAFO warning; confirm with /fafo confirm",
    metadata: meta("fafo", {
      argumentShape: "subcommand",
      transports: desktopAndBridge,
      sideEffectClass: "mode",
      modelTurn: "never",
      sessionScope: "global",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "interrupt",
    description: "Hard-cancel the active run; optional text starts a replacement turn",
    metadata: meta("interrupt", {
      argumentShape: "optional-text",
      transports: desktopAndBridge,
      sideEffectClass: "stateful",
      modelTurn: "never",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
  {
    name: "stop",
    description: "Stop this session or a named worker; prevent automatic restart until /resume",
    metadata: meta("stop", {
      argumentShape: "optional-text", transports: desktopAndBridge,
      sideEffectClass: "stateful", modelTurn: "never", sessionScope: "session",
      authRequirement: "bridge-sender", uiRequirement: "none", replyShape: "assistant-markdown",
    }),
  },
  {
    name: "resume",
    description: "Resume this session, resume a named worker, or resume and send instructions",
    metadata: meta("resume", {
      argumentShape: "optional-text", transports: desktopAndBridge,
      sideEffectClass: "stateful", modelTurn: "never", sessionScope: "session",
      authRequirement: "bridge-sender", uiRequirement: "none", replyShape: "assistant-markdown",
    }),
  },
  {
    name: "steer",
    description: "Queue guidance for the running generation without stopping it",
    metadata: meta("steer", {
      argumentShape: "optional-text",
      transports: desktopAndBridge,
      sideEffectClass: "stateful",
      modelTurn: "never",
      sessionScope: "session",
      authRequirement: "bridge-sender",
      uiRequirement: "none",
      replyShape: "assistant-markdown",
    }),
  },
];

const COMMAND_BY_NAME = new Map<string, SlashCommandDefinition>();
for (const command of SLASH_COMMANDS) {
  COMMAND_BY_NAME.set(command.name.toLowerCase(), command);
  for (const alias of command.metadata.aliases) {
    const key = alias.toLowerCase();
    if (!COMMAND_BY_NAME.has(key)) COMMAND_BY_NAME.set(key, command);
  }
}

interface FafoPendingIntent {
  expiresAt: number;
}

const fafoPendingIntents = new Map<string, FafoPendingIntent>();

export function skillCommandName(id: string): string {
  const alias = id
    .toLowerCase()
    .replace(/[\s_]+/g, "-")
    .replace(/-+skill$/, "")
    .replace(/^-+|-+$/g, "");
  if (!alias) return id.toLowerCase();
  const reserved = new Set(
    SLASH_COMMANDS.flatMap((command) => [command.name.toLowerCase(), ...command.metadata.aliases.map((item) => item.toLowerCase())]),
  );
  return reserved.has(alias) ? id.toLowerCase() : alias;
}

export function filterSlashCommands(
  prefix: string,
  extra: SlashCommandDefinition[] = [],
): SlashCommandDefinition[] {
  const normalized = prefix.trim().replace(/^\//, "").toLowerCase();
  return [...SLASH_COMMANDS, ...extra].filter((command) => {
    const label = command.displayName ?? command.name;
    return label.toLowerCase().startsWith(normalized) || command.name.startsWith(normalized);
  });
}

function fuzzyMatch(query: string, text: string): boolean {
  let offset = 0;
  for (const character of query) {
    offset = text.indexOf(character, offset);
    if (offset < 0) return false;
    offset += 1;
  }
  return true;
}

export function qualifiedExtensionName(entry: ExtensionEntry): string {
  return entry.origin === "plugin" && entry.namespace && !entry.id.startsWith(`${entry.namespace}:`)
    ? `${entry.namespace}:${entry.id}`
    : entry.id;
}

/** Friendly composer label only. Registry identity is always the full id.
 * Collapse plugin:skill when the names are identical and no other skill has
 * that short name. Do not collapse collisions or change command identifiers. */
export function displayExtensionName(entry: ExtensionEntry, entries: ExtensionEntry[]): string {
  const full = qualifiedExtensionName(entry);
  if (entry.kind !== "skill" || entry.origin !== "plugin" || !entry.namespace ||
      full !== `${entry.namespace}:${entry.namespace}`) return full;
  const short = entry.namespace.toLowerCase();
  return entries.some((other) => other.id !== entry.id && other.kind === "skill" &&
    qualifiedExtensionName(other).split(":").pop()?.toLowerCase() === short)
    ? full
    : entry.namespace;
}

/** Built-ins and registry entries share one grouped, fuzzy-searchable slash index. */
export function buildSlashPalette(query: string, entries: ExtensionEntry[]): SlashPaletteItem[] {
  const normalized = query.trim().replace(/^[/ $]/, "").toLowerCase();
  const candidates: SlashPaletteItem[] = [
    ...SLASH_COMMANDS.filter((command) => !command.hidden).map((command) => ({
      key: `builtin:${command.name}`,
      group: "Commands" as const,
      id: command.name,
      name: command.displayName ?? command.name,
      description: command.description,
      source: "Code Dweller",
      availability: "ready" as const,
      argumentHint: command.metadata.argumentShape === "none" ? null : command.metadata.argumentShape,
      collision: false,
      builtin: command,
    })),
    ...entries.map((entry) => ({
      key: `extension:${entry.kind}:${entry.id}`,
      group: entry.kind === "command" ? "Commands" as const : "Skills" as const,
      id: entry.id,
      name: displayExtensionName(entry, entries),
      description: entry.description,
      source: entry.ownerPluginId ?? entry.origin,
      availability: !entry.valid ? "invalid" as const : !entry.enabled ? "disabled" as const : "ready" as const,
      argumentHint: entry.argumentHint,
      collision: false,
      extension: entry,
    })),
  ];
  const collisions = new Map<string, number>();
  for (const item of candidates) {
    const shortName = item.name.split(":").pop()!.toLowerCase();
    collisions.set(shortName, (collisions.get(shortName) ?? 0) + 1);
  }
  return candidates
    .filter((item) => {
      if (!normalized) return true;
      const shortName = item.name.split(":").pop()!.toLowerCase();
      return [item.name.toLowerCase(), shortName, item.description.toLowerCase(),
        ...(item.extension ? [qualifiedExtensionName(item.extension).toLowerCase()] : [])].some((text) =>
        fuzzyMatch(normalized, text),
      );
    })
    .map((item) => {
      const shortName = item.name.split(":").pop()!.toLowerCase();
      return { ...item, collision: (collisions.get(shortName) ?? 0) > 1 };
    })
    .sort((left, right) => {
      if (left.group !== right.group) return left.group === "Commands" ? -1 : 1;
      const leftName = left.name.toLowerCase();
      const rightName = right.name.toLowerCase();
      const leftRank = !normalized || leftName.startsWith(normalized) ? 0 : 1;
      const rightRank = !normalized || rightName.startsWith(normalized) ? 0 : 1;
      return leftRank - rightRank || leftName.localeCompare(rightName);
    });
}

/** COMPOSER-DRAFT-001: resolve a persisted staged-command name (built-in,
 *  alias, or dynamic skill entry) back to its definition. Returns null when the
 *  name no longer exists so a restored draft degrades to plain text. */
export function resolveSlashCommand(
  name: string,
  extra: SlashCommandDefinition[] = [],
): SlashCommandDefinition | null {
  const normalized = name.trim().replace(/^\//, "").toLowerCase();
  if (!normalized) return null;
  const builtin = COMMAND_BY_NAME.get(normalized);
  if (builtin) return builtin;
  return (
    extra.find(
      (command) =>
        command.name.toLowerCase() === normalized ||
        command.metadata.aliases.some((alias) => alias.toLowerCase() === normalized),
    ) ?? null
  );
}

export function skillSlashCommandDefinitions(skills: SlashSkillEntry[]): SlashCommandDefinition[] {
  return skills
    .filter((skill) => skill.origin !== "sandbox" && !skill.validationError)
    .map((skill) => ({
      name: skillCommandName(skill.id),
      description: skill.description || skill.name,
      hidden: true,
      metadata: meta(skillCommandName(skill.id), {
        aliases: [skill.id],
        argumentShape: "skill-and-args",
        transports: desktopAndBridge,
        sideEffectClass: "prompt-expand",
        modelTurn: "always",
        sessionScope: "session",
        authRequirement: "bridge-sender",
        uiRequirement: "none",
        replyShape: "assistant-markdown",
      }),
    }));
}

export function parseSlashInput(input: string): { name: string; args: string[]; rawArgs: string } | null {
  const trimmed = input.trim();
  if (!trimmed.startsWith("/")) return null;
  const parts = trimmed.slice(1).split(/\s+/).filter(Boolean);
  if (!parts.length) return null;
  return {
    name: parts[0].toLowerCase(),
    args: parts.slice(1),
    rawArgs: trimmed.slice(parts[0].length + 1).trim(),
  };
}

export interface ActiveSlashToken {
  tokenStart: number;
  tokenEnd: number;
  query: string;
  followsWhitespace: boolean;
}

export function extractActiveInvocationToken(
  draft: string,
  caret: number,
  prefix: "/" | "$",
): ActiveSlashToken | null {
  const boundedCaret = Math.max(0, Math.min(caret, draft.length));
  const beforeCaret = draft.slice(0, boundedCaret);
  const escapedPrefix = prefix.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = new RegExp(`(?:^|\\s)${escapedPrefix}[^\\s]*$`).exec(beforeCaret);
  if (!match) return null;
  const tokenStart = match.index + match[0].search(new RegExp(escapedPrefix));
  const tokenEnd = tokenStart + (draft.slice(tokenStart).match(/^\S*/)?.[0].length ?? 0);
  return {
    tokenStart,
    tokenEnd,
    query: draft.slice(tokenStart + prefix.length, boundedCaret),
    followsWhitespace: tokenStart === 0 || /\s/.test(draft[tokenStart - 1] ?? ""),
  };
}

/**
 * Return the slash command token immediately surrounding the caret. A slash
 * is a command opener only at the beginning of the draft or after whitespace;
 * punctuation and ordinary word characters remain ordinary prose.
 */
export function extractActiveSlashToken(draft: string, caret: number): ActiveSlashToken | null {
  return extractActiveInvocationToken(draft, caret, "/");
}

/** A slash command found somewhere inside a draft, with the message that
 *  remains once the command token itself is lifted out. */
export interface EmbeddedSlashCommand {
  command: SlashCommandDefinition;
  tokenStart: number;
  tokenEnd: number;
  /** The token exactly as typed, e.g. `/some-skill`. */
  token: string;
  /** Everything the user wrote apart from the token — the command's arguments. */
  rest: string;
}

/** Every `/word` in a draft that opens at the start or after whitespace.
 *  Punctuation-adjacent slashes (paths, URLs, dates) are not command openers. */
export function slashTokenSpans(draft: string): Array<{ start: number; end: number; name: string }> {
  const spans: Array<{ start: number; end: number; name: string }> = [];
  const pattern = /(^|\s)(\/[^\s]+)/g;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(draft)) !== null) {
    const start = match.index + match[1].length;
    spans.push({ start, end: start + match[2].length, name: match[2].slice(1) });
  }
  return spans;
}

/**
 * Find the command a draft is invoking, wherever the user put it.
 *
 * A slash command is a command because of what it is, not where it sits. The
 * previous rule only dispatched a draft that *began* with `/`, so a command
 * written mid-sentence autocompleted, looked accepted, and then went to the
 * model as ordinary prose — the request silently became a description of
 * itself. The first token that resolves to a real command wins; unknown
 * tokens stay prose.
 */
export function findEmbeddedSlashCommands(
  draft: string,
  extra: SlashCommandDefinition[] = [],
): EmbeddedSlashCommand[] {
  const resolved = slashTokenSpans(draft)
    .map((span) => ({ span, command: resolveSlashCommand(span.name, extra) }))
    .filter((entry): entry is { span: { start: number; end: number; name: string }; command: SlashCommandDefinition } =>
      entry.command !== null,
    );
  if (resolved.length === 0) return [];
  // Each command owns the prose that follows it, up to the next command. Any
  // text written before the first command belongs to that first command —
  // "check the repo then /some-skill ship it" is one request, not a
  // stray fragment plus a bare command.
  const lead = draft.slice(0, resolved[0].span.start);
  return resolved.map(({ span, command }, index) => {
    const next = resolved[index + 1]?.span.start ?? draft.length;
    const following = draft.slice(span.end, next);
    // A resume instruction is a real user prompt: retain its paragraph breaks
    // instead of flattening them as ordinary slash-command arguments.
    const rest = command.name === "resume"
      ? `${index === 0 ? lead : ""}${following}`.trim()
      : `${index === 0 ? lead : ""} ${following}`.replace(/\s+/g, " ").trim();
    return { command, tokenStart: span.start, tokenEnd: span.end, token: draft.slice(span.start, span.end), rest };
  });
}

/** Selected chips precede inline commands for dispatch. The visible draft is
 * independent, and text beside a command that takes no arguments stays prose. */
export function composerSlashSubmission(
  draft: string,
  chips: readonly { token: string; definition: SlashCommandDefinition }[],
  extra: SlashCommandDefinition[] = [],
) {
  const visibleMessage = draft.trim();
  const input = [...chips.map(({ token }) => token), visibleMessage].filter(Boolean).join(" ");
  const embedded = findEmbeddedSlashCommands(input, extra).map((entry, index) => ({
    ...entry,
    command: chips[index]?.definition ?? entry.command,
  }));
  const prose: string[] = [];
  const commands = embedded.map((entry, index) => {
    if (entry.command.metadata.argumentShape !== "none") {
      return { definition: entry.command, input: entry.rest ? `${entry.token} ${entry.rest}` : entry.token };
    }
    if (index === 0) prose.push(input.slice(0, entry.tokenStart));
    prose.push(input.slice(entry.tokenEnd, embedded[index + 1]?.tokenStart ?? input.length));
    return { definition: entry.command, input: entry.token };
  });
  return { visibleMessage, commands, message: embedded.length ? prose.join("").trim() : visibleMessage };
}

export interface ComposerSlashProgress {
  next: number;
  forwarded: string[];
}

export async function dispatchComposerSlashSubmission(
  submission: ReturnType<typeof composerSlashSubmission>,
  context: SlashCommandContext,
  progress: ComposerSlashProgress,
  send: (content: string, modelContent?: string) => Promise<void>,
  hasAttachments: boolean,
): Promise<boolean> {
  for (const command of submission.commands.slice(progress.next)) {
    const result = await dispatchSlashCommand(command.input, {
      ...context,
      visibleMessage: submission.visibleMessage || undefined,
    });
    if (!result.handled || result.keepInput) return false;
    if (result.forwardMessage) progress.forwarded.push(result.forwardMessage);
    progress.next += 1;
  }
  const modelContent = progress.forwarded.includes(submission.visibleMessage)
    ? submission.visibleMessage
    : [submission.message, ...progress.forwarded].filter(Boolean).join("\n\n");
  const sendsAttachments = hasAttachments &&
    submission.commands.every(({ definition }) => definition.metadata.argumentShape === "none");
  if (modelContent || sendsAttachments) {
    await send(submission.visibleMessage, modelContent && modelContent !== submission.visibleMessage ? modelContent : undefined);
  }
  return true;
}

/** The slash token the caret sits at the end of, if any. Backspace uses this
 *  to remove a command as one unit rather than a letter at a time. */
export function slashTokenEndingAt(draft: string, caret: number): { start: number; end: number } | null {
  return slashTokenSpans(draft).find((span) => span.end === caret) ?? null;
}

export function replaceActiveSlashToken(
  draft: string,
  caret: number,
  replacement: string,
): { draft: string; caret: number } {
  const token = extractActiveSlashToken(draft, caret);
  if (!token) return { draft, caret: Math.max(0, Math.min(caret, draft.length)) };
  return {
    draft: `${draft.slice(0, token.tokenStart)}${replacement}${draft.slice(token.tokenEnd)}`,
    caret: token.tokenStart + replacement.length,
  };
}

export function slashHelpText(transport: SlashTransport = "desktop"): string {
  const commands = SLASH_COMMANDS.filter((command) => !command.hidden && command.metadata.transports.includes(transport))
    .map((command) => `**/${command.name}** - ${command.description}`)
    .join("\n");
  return `**Available commands**\n\n${commands}`;
}

export function parseLoopInterval(token: string): {
  intervalCount: number;
  intervalUnit: "minutes" | "hours" | "days";
} | null {
  const match = /^(\d+)\s*(m|min|mins|minute|minutes|h|hr|hrs|hour|hours|d|day|days)$/i.exec(token.trim());
  if (!match) return null;
  const count = Number.parseInt(match[1], 10);
  if (!Number.isFinite(count) || count <= 0) return null;
  const unit = match[2].toLowerCase();
  const intervalUnit = unit.startsWith("d") ? "days" : unit.startsWith("h") ? "hours" : "minutes";
  return { intervalCount: count, intervalUnit };
}

function errorText(error: unknown): string {
  return describeError(error);
}

function commandFor(name: string): SlashCommandDefinition | undefined {
  return COMMAND_BY_NAME.get(name.toLowerCase());
}

async function emitSlashEvent(
  context: SlashCommandContext,
  phase: SlashRuntimeEvent["phase"],
  event: Omit<SlashRuntimeEvent, "phase" | "transport" | "sessionId" | "operatorId" | "bridgeConversationId">,
): Promise<void> {
  const transport = context.transport ?? "desktop";
  await context.emitRuntimeEvent?.({
    phase,
    transport,
    sessionId: context.sessionId ?? null,
    operatorId: context.operatorId ?? null,
    bridgeConversationId: context.bridgeConversationId ?? null,
    ...event,
  });
}

function isBridge(context: SlashCommandContext): boolean {
  return (context.transport ?? "desktop") === "bridge";
}

function reply(context: SlashCommandContext, content: string): void {
  context.insertAssistantMessage(content);
}

function bridgeReply(context: SlashCommandContext, content: string): void {
  if (isBridge(context)) reply(context, content);
}

function commandUnavailable(command: SlashCommandDefinition, transport: SlashTransport): string {
  if (transport === "bridge") {
    return `/${command.name} is not available from messaging bridges.`;
  }
  return `/${command.name} is not available from this surface.`;
}

async function handleGoal(args: string[], context: SlashCommandContext): Promise<SlashDispatchResult> {
  const text = args.join(" ").trim();
  const done: SlashDispatchResult = { handled: true, keepInput: false, commandName: "goal" };
  if (!text) {
    const current = context.getSessionGoal();
    bridgeReply(context, current ? `Session goal: ${current}` : "No session goal set.");
    return done;
  }
  const lowered = text.toLowerCase();
  if (lowered === "clear" || lowered === "none" || lowered === "off" || lowered === "reset") {
    await context.setSessionGoal(null);
    bridgeReply(context, "Session goal cleared.");
    await emitSlashEvent(context, "state_changed", { command: "goal", canonicalCommand: "goal", outcome: "goal_cleared" });
    return done;
  }
  await context.setSessionGoal(text);
  bridgeReply(context, "Session goal set.");
  await emitSlashEvent(context, "state_changed", { command: "goal", canonicalCommand: "goal", outcome: "goal_set" });
  // The desktop composer sends this once as a normal user message, not as a
  // synthetic assistant status panel. Bridge transport retains its reply-only
  // behavior because its router has no forwardMessage dispatch.
  return isBridge(context) ? done : { ...done, forwardMessage: text };
}

async function handleSkills(args: string[], context: SlashCommandContext): Promise<SlashDispatchResult> {
  // SLASH-STAGE-001: /skills answers with the skill list on every transport.
  // It used to reset the desktop composer back to "/" — programmed to erase
  // itself instead of doing anything.
  const done: SlashDispatchResult = { handled: true, keepInput: false, commandName: "skills" };
  const filter = args.join(" ").trim().toLowerCase();
  try {
    const skills = (await context.listSkills()).filter((skill) => skill.origin !== "sandbox" && !skill.validationError);
    const matches = filter
      ? skills.filter(
          (skill) =>
            skillCommandName(skill.id).includes(filter) ||
            skill.id.toLowerCase().includes(filter) ||
            skill.name.toLowerCase().includes(filter),
        )
      : skills;
    if (matches.length === 0) {
      reply(context, filter ? `No skills match **${filter}**.` : "No invocable skills are available.");
      return done;
    }
    const shown = matches.slice(0, 10);
    const conciseDescription = (value: string): string => {
      const singleLine = value.replace(/\s+/g, " ").trim();
      if (singleLine.length <= 105) return singleLine;
      const prefix = singleLine.slice(0, 102);
      const wordBoundary = prefix.lastIndexOf(" ");
      return `${prefix.slice(0, wordBoundary > 65 ? wordBoundary : 102).trimEnd()}…`;
    };
    // Markdown bullets force one visible row per skill. Bare newlines in
    // Markdown paragraphs render as spaces and cause the reported text wall.
    const escapeMarkdown = (value: string) => value.replace(/([\\*_{}\[\]()<>`#+.!|])/g, "\\$1");
    const rows = shown.map((skill) =>
      `- \`/${skillCommandName(skill.id)}\` — ${escapeMarkdown(conciseDescription(skill.description || skill.name))}`,
    );
    const heading = filter ? `**Skills matching "${escapeMarkdown(filter)}"**` : `**Skills** (${matches.length} available)`;
    const remainder = matches.length - shown.length;
    const footer = remainder > 0
      ? `Showing ${shown.length} of ${matches.length}. Narrow the list with \`/skills <name>\`.`
      : `Showing ${matches.length} ${matches.length === 1 ? "skill" : "skills"}.`;
    const pickerHint = isBridge(context)
      ? "Run a skill with its listed slash command."
      : "To browse and select a skill without sending a message, type `$` in the composer and search by name.";
    reply(context, `${heading}\n\n${rows.join("\n")}\n\n${footer}\n\n${pickerHint}`);
  } catch (error) {
    reply(context, `Could not read skills: ${errorText(error)}`);
  }
  return done;
}

/**
 * Runs a skill. Returns `true` when the invocation was **refused** (nothing was
 * sent) so the caller can keep the user's composer input instead of clearing
 * it — a refusal must never swallow the prompt the user typed. Returns `false`
 * once the skill has actually been dispatched.
 */
async function runSkill(match: SlashSkillEntry, rest: string, context: SlashCommandContext): Promise<boolean> {
  if (context.invokeSkill) {
    try {
      await context.invokeSkill(match, rest, context.visibleMessage);
      bridgeReply(context, `Running skill **${match.name}**.`);
      await emitSlashEvent(context, "state_changed", {
        command: match.id,
        canonicalCommand: "skill",
        outcome: "skill_invoked",
        metadata: { skillId: match.id },
      });
      return false;
    } catch (error) {
      reply(context, `Could not run **${match.id}**: ${errorText(error)}`);
      return true;
    }
  }

  if (!context.readSkill || !context.sendSkill) {
    reply(context, `Could not run **${match.id}**: skill invocation is unavailable on this surface.`);
    return true;
  }
  let body: { id: string; name: string; content: string };
  try {
    body = await context.readSkill(match.id);
  } catch (error) {
    reply(context, `Could not read **${match.id}**: ${errorText(error)}`);
    return true;
  }
  try {
    await context.sendSkill({ id: body.id, name: body.name, content: body.content }, rest, context.visibleMessage);
    bridgeReply(context, `Running skill **${body.name}**.`);
    await emitSlashEvent(context, "state_changed", {
      command: match.id,
      canonicalCommand: "skill",
      outcome: "skill_invoked",
      metadata: { skillId: match.id },
    });
    return false;
  } catch (error) {
    reply(context, `Could not run **${match.id}**: ${errorText(error)}`);
    // sendSkill owns persistence of the submitted user turn. Once dispatch
    // starts, restoring the composer duplicates a message already in chat.
    return false;
  }
}

/**
 * `/image` is a thin wrapper: it invokes the same `create_image` tool the model
 * would call on its own (image-generation spec §6.2), so there is one code path
 * and one permission gate whether the request arrives as prose or as a command.
 *
 * §5 is why availability is checked *first*. With no ChatGPT subscription
 * connected the command must be unavailable with the reason given — not
 * silently absent, and not a runtime failure after the user has already
 * committed to the request.
 */
async function handleImage(
  args: string[],
  context: SlashCommandContext,
): Promise<SlashDispatchResult> {
  const done: SlashDispatchResult = { handled: true, keepInput: false, commandName: "image" };
  const prompt = args.join(" ").trim();
  if (!prompt) {
    reply(context, "Describe the image: `/image a lighthouse in fog`.");
    return { ...done, keepInput: true };
  }
  let availability: ImageGenerationAvailability;
  try {
    availability = await imageGenerationAvailability();
  } catch (error) {
    reply(context, `Could not check image generation availability: ${errorText(error)}`);
    return { ...done, keepInput: true };
  }
  if (!availability.available) {
    reply(context, `**Image generation is unavailable.** ${availability.reason ?? availability.disclosure}`);
    await emitSlashEvent(context, "refused", {
      command: "image",
      canonicalCommand: "image",
      reason: availability.reason ?? "provider not connected",
    });
    return { ...done, keepInput: true };
  }
  try {
    await context.sendSkill(
      {
        id: "image",
        name: "Generate image",
        content: [
          "The user asked for an image. Call the `create_image` tool with their request as the prompt.",
          "",
          availability.disclosure,
          "",
          "Do not describe an image instead of generating one, and do not ask for clarification unless the request is genuinely unusable. After the tool returns, the image is already displayed to the user — say what you generated rather than restating the prompt.",
        ].join("\n"),
      },
      prompt,
    );
  } catch (error) {
    reply(context, `Could not start image generation: ${errorText(error)}`);
    return done;
  }
  await emitSlashEvent(context, "state_changed", {
    command: "image",
    canonicalCommand: "image",
    outcome: "image_requested",
    metadata: { providerId: availability.providerId },
  });
  return done;
}

async function handleSkill(args: string[], context: SlashCommandContext): Promise<SlashDispatchResult> {
  const done: SlashDispatchResult = { handled: true, keepInput: false, commandName: "skill" };
  const id = args[0];
  if (!id) {
    reply(context, "Type `/` and pick a skill by name. List them with `/skills`.");
    return done;
  }
  const rest = args.slice(1).join(" ");
  let skills: SlashSkillEntry[];
  try {
    skills = await context.listSkills();
  } catch (error) {
    reply(context, `Could not read skills: ${errorText(error)}`);
    return done;
  }
  const match = skills.find(
    (skill) => !skill.validationError && (skill.id.toLowerCase() === id.toLowerCase() || skillCommandName(skill.id) === id.toLowerCase()),
  );
  if (!match) {
    reply(context, `No skill named **${id}**. List available skills with \`/skills\`.`);
    return done;
  }
  if (match.origin === "sandbox") {
    reply(context, `**${match.id}** is a sandbox skill; promote it to \`skills/\` first.`);
    return done;
  }
  const refused = await runSkill(match, rest, context);
  return { ...done, keepInput: refused };
}

async function handleLoop(args: string[], context: SlashCommandContext): Promise<SlashDispatchResult> {
  const done: SlashDispatchResult = { handled: true, keepInput: false, commandName: "loop" };
  const sub = args[0]?.toLowerCase();

  if (!args.length) {
    let loops: SlashLoopEntry[];
    try {
      loops = await context.listLoops();
    } catch (error) {
      reply(context, `Could not read loops: ${errorText(error)}`);
      return done;
    }
    if (loops.length === 0) {
      reply(context, "No loops running. Start one with `/loop <interval> <prompt>`, e.g. `/loop 30m check the build`.");
      return done;
    }
    const lines = loops
      .map((loop, index) => {
        const every = `every ${loop.intervalCount} ${loop.intervalUnit}`;
        const state = loop.enabled ? "active" : "paused";
        const next = loop.nextRunAt ? `, next ${new Date(loop.nextRunAt).toLocaleString()}` : "";
        return `${index + 1}. **${loop.taskDescription || loop.title}** - ${every}, ${state}${next}`;
      })
      .join("\n");
    reply(context, `**Loops** (${loops.length})\n\n${lines}\n\n_Stop one with_ \`/loop stop <number>\`.`);
    return done;
  }

  if (sub === "stop" || sub === "delete" || sub === "cancel") {
    const target = args[1];
    if (!target) {
      reply(context, "Usage: `/loop stop <number>` (numbers come from `/loop`).");
      return done;
    }
    try {
      const result = await context.stopLoop(target);
      reply(context, result.ok ? "Loop stopped." : `Could not stop loop: ${result.reason ?? "not found"}.`);
      await emitSlashEvent(context, "state_changed", { command: "loop", canonicalCommand: "loop", outcome: result.ok ? "loop_stopped" : "loop_stop_failed" });
    } catch (error) {
      reply(context, `Could not stop loop: ${errorText(error)}`);
    }
    return done;
  }

  const interval = parseLoopInterval(args[0]);
  if (!interval) {
    reply(context, "Couldn't read the interval. Use `/loop <interval> <prompt>`, e.g. `/loop 30m check the build`.");
    return done;
  }
  const prompt = args.slice(1).join(" ").trim();
  if (!prompt) {
    reply(context, "Add a prompt: `/loop <interval> <prompt>`.");
    return done;
  }
  try {
    const result = await context.createLoop({ ...interval, prompt });
    reply(
      context,
      result.ok
        ? `**Loop created** - every ${interval.intervalCount} ${interval.intervalUnit}: ${prompt}\n\nList or stop loops in this session with \`/loop\`.`
        : `Could not create loop: ${result.reason ?? "unknown error"}.`,
    );
    await emitSlashEvent(context, "state_changed", { command: "loop", canonicalCommand: "loop", outcome: result.ok ? "loop_created" : "loop_create_failed" });
  } catch (error) {
    reply(context, `Could not create loop: ${errorText(error)}`);
  }
  return done;
}

async function handlePlanDecision(
  commandName: "accept-plan" | "request-changes" | "cancel-plan",
  args: string[],
  context: SlashCommandContext,
): Promise<SlashDispatchResult> {
  const done: SlashDispatchResult = { handled: true, keepInput: false, commandName };
  const current = context.getPlanArtifact?.() ?? null;
  if (!current) {
    const message = "No plan waiting for acceptance";
    reply(context, message);
    await emitSlashEvent(context, "refused", { command: commandName, canonicalCommand: commandName, reason: message });
    return done;
  }
  if (current.status !== "awaiting_acceptance") {
    const message =
      commandName === "cancel-plan"
        ? "Plan cannot be cancelled from its current state"
        : "No plan waiting for acceptance";
    reply(context, message);
    await emitSlashEvent(context, "refused", { command: commandName, canonicalCommand: commandName, reason: message });
    return done;
  }
  if (commandName === "request-changes") {
    const note = args.join(" ").trim();
    if (!note) {
      reply(context, "Note required");
      await emitSlashEvent(context, "refused", { command: commandName, canonicalCommand: commandName, reason: "Note required" });
      return done;
    }
    if (!context.respondToPlan) {
      reply(context, "Plan response is unavailable on this surface.");
      return done;
    }
    const ok = await context.respondToPlan("reject", note);
    reply(context, ok ? "Plan changes requested." : "No plan waiting for acceptance");
    await emitSlashEvent(context, ok ? "state_changed" : "refused", {
      command: commandName,
      canonicalCommand: commandName,
      outcome: ok ? "plan_rejected" : "plan_response_failed",
      reason: ok ? null : "No plan waiting for acceptance",
      metadata: { planId: current.planId },
    });
    return done;
  }
  if (!context.respondToPlan) {
    reply(context, "Plan response is unavailable on this surface.");
    return done;
  }
  const decision = commandName === "accept-plan" ? "accept" : "cancel";
  const ok = await context.respondToPlan(decision);
  if (commandName === "cancel-plan" && !ok) {
    reply(context, "Plan cannot be cancelled from its current state");
  } else {
    reply(context, ok ? (decision === "accept" ? "Plan accepted." : "Plan cancelled.") : "No plan waiting for acceptance");
  }
  await emitSlashEvent(context, ok ? "state_changed" : "refused", {
    command: commandName,
    canonicalCommand: commandName,
    outcome: ok ? `plan_${decision}ed` : "plan_response_failed",
    reason: ok ? null : commandName === "cancel-plan" ? "Plan cannot be cancelled from its current state" : "No plan waiting for acceptance",
    metadata: { planId: current.planId },
  });
  return done;
}

async function pendingPermissionTarget(context: SlashCommandContext): Promise<SlashPermissionRequest | string> {
  const pending = await Promise.resolve(context.getPendingPermissions?.() ?? []);
  if (pending.length === 0) return "No pending permission request";
  if (pending.length > 1) return "Ambiguous permission target";
  return pending[0];
}

async function handlePermissionCommand(
  commandName: "allow" | "allow-session" | "deny",
  args: string[],
  context: SlashCommandContext,
): Promise<SlashDispatchResult> {
  const done: SlashDispatchResult = { handled: true, keepInput: false, commandName };
  const target = await pendingPermissionTarget(context);
  if (typeof target === "string") {
    reply(context, target);
    await emitSlashEvent(context, "refused", { command: commandName, canonicalCommand: commandName, reason: target });
    return done;
  }
  if (!context.respondToPermission) {
    reply(context, "Permission response is unavailable on this surface.");
    return done;
  }
  const decision: SlashPermissionDecision =
    commandName === "allow-session" ? "session" : commandName === "deny" ? "deny" : "allow";
  const note = commandName === "deny" ? args.join(" ").trim() || undefined : undefined;
  await context.respondToPermission(target.requestId, decision, note);
  const text =
    decision === "allow"
      ? "Permission request allowed once."
      : decision === "session"
        ? "Permission request allowed for this session."
        : "Permission request denied.";
  reply(context, text);
  await emitSlashEvent(context, "state_changed", {
    command: commandName,
    canonicalCommand: commandName,
    outcome: `permission_${decision}`,
    metadata: { requestId: target.requestId },
  });
  return done;
}

function fafoIntentKey(context: SlashCommandContext): string {
  return [
    context.transport ?? "desktop",
    context.sessionId ?? "global",
    context.operatorId ?? "local",
    context.bridgeConversationId ?? "local",
  ].join(":");
}

const INTERACTION_MODE_LABELS: Record<SlashInteractionMode, string> = {
  caveman: "Caveman",
  agentic: "Agentic Caveman",
  code: "Code Dweller",
};

function parseInteractionMode(value: string | undefined): SlashInteractionMode | null {
  switch (value?.toLowerCase()) {
    case "caveman":
      return "caveman";
    case "agentic":
    case "agentic-caveman":
      return "agentic";
    case "code":
    case "code-dweller":
      return "code";
    default:
      return null;
  }
}

async function handleInteractionModeCommand(
  args: string[],
  context: SlashCommandContext,
): Promise<SlashDispatchResult> {
  const done: SlashDispatchResult = { handled: true, keepInput: false, commandName: "mode" };
  if (!context.getInteractionMode || !context.setInteractionMode) {
    reply(context, "Interaction mode controls are unavailable on this surface.");
    return done;
  }
  if (args.length === 0) {
    const mode = await context.getInteractionMode();
    reply(
      context,
      `Current mode: ${INTERACTION_MODE_LABELS[mode]}\n\nUsage: /mode caveman | agentic | code`,
    );
    return done;
  }
  const mode = parseInteractionMode(args.join("-"));
  if (!mode) {
    const reason = "Usage: /mode caveman | agentic | code";
    reply(context, reason);
    await emitSlashEvent(context, "refused", {
      command: "mode",
      canonicalCommand: "mode",
      reason,
    });
    return done;
  }
  await context.setInteractionMode(mode);
  reply(context, `Mode changed: ${INTERACTION_MODE_LABELS[mode]}`);
  await emitSlashEvent(context, "state_changed", {
    command: "mode",
    canonicalCommand: "mode",
    outcome: `interaction_mode_${mode}`,
  });
  return done;
}

async function currentMode(context: SlashCommandContext): Promise<SlashPermissionMode> {
  return (await Promise.resolve(context.getPermissionMode?.() ?? "ask")) || "ask";
}

async function handleModeCommand(
  commandName: "ask" | "autonomous" | "fafo",
  args: string[],
  context: SlashCommandContext,
): Promise<SlashDispatchResult> {
  const done: SlashDispatchResult = { handled: true, keepInput: false, commandName };
  if (!context.setPermissionMode) {
    reply(context, "Permission mode controls are unavailable on this surface.");
    return done;
  }
  if (commandName === "ask" || commandName === "autonomous") {
    await context.setPermissionMode(commandName);
    reply(context, commandName === "ask" ? "Permission mode set to Ask." : "Permission mode set to Autonomous.");
    await emitSlashEvent(context, "state_changed", {
      command: commandName,
      canonicalCommand: commandName,
      outcome: `mode_${commandName}`,
    });
    return done;
  }

  const mode = await currentMode(context);
  const sub = args[0]?.toLowerCase();
  const key = fafoIntentKey(context);
  if (mode === "fafo") {
    reply(context, "Already in FAFO");
    await emitSlashEvent(context, "refused", { command: "fafo", canonicalCommand: "fafo", reason: "Already in FAFO" });
    return done;
  }
  if (sub === "confirm") {
    const intent = fafoPendingIntents.get(key);
    if (!intent) {
      reply(context, "Run /fafo first, then /fafo confirm");
      await emitSlashEvent(context, "refused", { command: "fafo", canonicalCommand: "fafo", reason: "Run /fafo first, then /fafo confirm" });
      return done;
    }
    if (Date.now() > intent.expiresAt) {
      fafoPendingIntents.delete(key);
      reply(context, "FAFO confirmation expired. Run /fafo again");
      await emitSlashEvent(context, "refused", { command: "fafo", canonicalCommand: "fafo", reason: "FAFO confirmation expired. Run /fafo again" });
      return done;
    }
    fafoPendingIntents.delete(key);
    await context.setPermissionMode("fafo");
    reply(context, "FAFO enabled.");
    await emitSlashEvent(context, "state_changed", { command: "fafo", canonicalCommand: "fafo", outcome: "fafo_enabled" });
    return done;
  }

  fafoPendingIntents.set(key, { expiresAt: Date.now() + FAFO_CONFIRMATION_TTL_MS });
  reply(
    context,
    `${fafoWarningText(context.getAgentName?.() ?? "The agent")}\n\nRun \`/fafo confirm\` within ${Math.floor(
      FAFO_CONFIRMATION_TTL_MS / 1000,
    )} seconds to enable it.`,
  );
  await emitSlashEvent(context, "state_changed", { command: "fafo", canonicalCommand: "fafo", outcome: "fafo_intent_armed" });
  return done;
}

async function dispatchParsedCommand(
  parsed: { name: string; args: string[]; rawArgs?: string },
  context: SlashCommandContext,
): Promise<SlashDispatchResult> {
  switch (parsed.name) {
    case "help":
      reply(context, slashHelpText(context.transport ?? "desktop"));
      return { handled: true, keepInput: false, commandName: "help" };
    case "new":
      await context.startNewSession();
      bridgeReply(context, "Started a fresh session.");
      await emitSlashEvent(context, "state_changed", { command: "new", canonicalCommand: "new", outcome: "session_created" });
      return { handled: true, keepInput: false, commandName: "new" };
    case "discord":
    case "telegram":
    case "whatsapp": {
      const name = parsed.name;
      try {
        if (parsed.args.length) throw new Error(`/${name} connects the current Code Dweller conversation and takes no arguments.`);
        if (!context.connectBridgeSession) throw new Error("Bridge connections are available in a saved desktop session.");
        await context.connectBridgeSession(name);
        reply(context, `${name === "whatsapp" ? "WhatsApp" : name === "telegram" ? "Telegram" : "Discord"} connected to this session. Its tag has moved here.`);
        await emitSlashEvent(context, "state_changed", { command: name, canonicalCommand: name, outcome: "bridge_session_connected" });
        return { handled: true, keepInput: false, commandName: name };
      } catch (error) {
        const reason = error instanceof Error ? error.message : String(error);
        reply(context, reason);
        await emitSlashEvent(context, "refused", { command: name, canonicalCommand: name, reason });
        return { handled: true, keepInput: true, commandName: name };
      }
    }
    case "mode":
      return handleInteractionModeCommand(parsed.args, context);
    case "goal":
      return handleGoal(parsed.args, context);
    case "skills":
      return handleSkills(parsed.args, context);
    case "skill":
      return handleSkill(parsed.args, context);
    case "loop":
      return handleLoop(parsed.args, context);
    case "compact": {
      const directive = parsed.args.join(" ").trim();
      const result = await slashCompact(directive);
      await context.runCompact("manual", directive);
      bridgeReply(context, result.compactFired ? "Compaction triggered." : "Compaction did not run.");
      await emitSlashEvent(context, "state_changed", { command: "compact", canonicalCommand: "compact", outcome: "compact_triggered" });
      return {
        handled: true,
        keepInput: false,
        commandName: "compact",
        compactTriggered: result.compactFired,
      };
    }
    case "image":
      return handleImage(parsed.args, context);
    case "model":
      context.openModelCenter();
      return { handled: true, keepInput: false, commandName: "model" };
    case "publish-issue":
      if (!context.openIssueComposer) {
        reply(context, "Issue publishing is available in the Code Dweller desktop app.");
        return { handled: true, keepInput: false, commandName: "publish-issue" };
      }
      await context.openIssueComposer();
      return { handled: true, keepInput: false, commandName: "publish-issue" };
    case "plan":
      context.armPlanFirst();
      const inlineRequest = parsed.args.join(" ").trim();
      if (inlineRequest) {
        await emitSlashEvent(context, "state_changed", {
          command: "plan",
          canonicalCommand: "plan",
          outcome: "plan_first_inline_forwarded",
        });
        return {
          handled: true,
          keepInput: false,
          commandName: "plan",
          forwardMessage: context.visibleMessage ?? inlineRequest,
        };
      }
      reply(
        context,
        "**Plan-first armed.** Your next message runs the plan workflow: I write an implementation plan to the Artifacts tab for your review before touching anything.",
      );
      await emitSlashEvent(context, "state_changed", { command: "plan", canonicalCommand: "plan", outcome: "plan_first_armed" });
      return { handled: true, keepInput: false, commandName: "plan" };
    case "accept-plan":
    case "request-changes":
    case "cancel-plan":
      return handlePlanDecision(parsed.name, parsed.args, context);
    case "allow":
    case "allow-session":
    case "deny":
      return handlePermissionCommand(parsed.name, parsed.args, context);
    case "ask":
    case "autonomous":
    case "fafo":
      return handleModeCommand(parsed.name, parsed.args, context);
    case "interrupt": {
      const text = parsed.args.join(" ").trim();
      if (text) {
        const interrupted = await context.interrupt(text);
        if (!interrupted) {
          reply(context, "Nothing is running to interrupt. Send it as a normal message instead.");
          return { handled: true, keepInput: true, commandName: "interrupt" };
        }
        reply(context, "Interrupted active generation and started the replacement turn.");
        await emitSlashEvent(context, "state_changed", { command: "interrupt", canonicalCommand: "interrupt", outcome: "interrupted_replacement_started" });
        return { handled: true, keepInput: false, commandName: "interrupt" };
      }
      const stopped = await context.interrupt();
      reply(context, stopped ? "Interrupted active generation." : "No active generation to interrupt.");
      await emitSlashEvent(context, "state_changed", { command: "interrupt", canonicalCommand: "interrupt", outcome: stopped ? "interrupted" : "no_active_generation" });
      return { handled: true, keepInput: false, commandName: "interrupt" };
    }
    case "stop": {
      if (!context.stopSession) { reply(context, "Session stop is unavailable on this surface."); return { handled: true, keepInput: false, commandName: "stop" }; }
      const result = await context.stopSession(parsed.args.join(" ").trim() || undefined);
      reply(context, `Session stopped. Cancelled ${result.cancelledRequests} active request(s). Unread messages remain queued; nothing will restart automatically. Use /resume or send a new message to continue.`);
      await emitSlashEvent(context, "state_changed", { command: "stop", canonicalCommand: "stop", outcome: "session_stopped" });
      return { handled: true, keepInput: false, commandName: "stop" };
    }
    case "resume": {
      if (!context.resumeSession) { reply(context, "Session resume is unavailable on this surface."); return { handled: true, keepInput: false, commandName: "resume" }; }
      const text = (parsed.rawArgs ?? parsed.args.join(" ")).trim();
      // A worker target is an EXACT roster identity. Arbitrary prose is not
      // a worker name. The backend checks ownership before lifting the hold.
      const roster = text ? await context.listResumeTargets?.() ?? [] : [];
      const matched = roster.find((worker) => [worker.id, worker.name].some((identity) =>
        identity.toLowerCase() === text.toLowerCase()));
      // A known worker name followed by more words is ambiguous. Fail before
      // mutating a session; never send it to the parent by accident.
      if (!matched && roster.some((worker) =>
        [worker.id, worker.name].some((identity) =>
          text.toLowerCase().startsWith(`${identity.toLowerCase()} `)))) {
        throw new Error("/resume accepts either a worker name or instructions for the current session, not both. Resume the worker first, then send instructions in its session.");
      }
      const target = matched?.id;
      const instructions = matched ? "" : text;
      const result = await context.resumeSession(target);
      reply(context, result.resumed ? "Session resumed. Pending messages were preserved and remain available for the next turn." : "Session was not user-stopped.");
      await emitSlashEvent(context, "state_changed", { command: "resume", canonicalCommand: "resume", outcome: result.resumed ? "session_resumed" : "no_stop_hold" });
      return { handled: true, keepInput: false, commandName: "resume", ...(instructions ? { forwardMessage: instructions } : {}) };
    }
    case "steer": {
      const text = parsed.args.join(" ").trim();
      if (!text) {
        reply(context, "Use `/steer <message>` to queue guidance for the active generation.");
        return { handled: true, keepInput: false, commandName: "steer" };
      }
      const steered = await context.steer(text);
      if (!steered) {
        reply(context, "Nothing is running to steer. Send it as a normal message instead.");
        return { handled: true, keepInput: true, commandName: "steer" };
      }
      bridgeReply(context, "Queued guidance for the active generation.");
      await emitSlashEvent(context, "state_changed", { command: "steer", canonicalCommand: "steer", outcome: "steered" });
      return { handled: true, keepInput: false, commandName: "steer" };
    }
    default:
      break;
  }

  let skills: SlashSkillEntry[];
  try {
    skills = await context.listSkills();
  } catch {
    return { handled: false, keepInput: false };
  }
  const match = skills.find(
    (skill) =>
      skill.origin !== "sandbox" && !skill.validationError &&
      (skill.id.toLowerCase() === parsed.name || skillCommandName(skill.id) === parsed.name),
  );
  if (!match) return { handled: false, keepInput: false };
  const refused = await runSkill(match, parsed.args.join(" "), context);
  return { handled: true, keepInput: refused, commandName: match.id };
}

export async function dispatchSlashCommand(
  input: string,
  context: SlashCommandContext,
): Promise<SlashDispatchResult> {
  const transport = context.transport ?? "desktop";
  await emitSlashEvent(context, "received", { input, command: null, canonicalCommand: null });
  const parsed = parseSlashInput(input);
  if (!parsed) return { handled: false, keepInput: false };
  await emitSlashEvent(context, "parsed", { input, command: parsed.name, canonicalCommand: commandFor(parsed.name)?.name ?? null });

  const command = commandFor(parsed.name);
  if (command) {
    const allowedTransport = command.metadata.transports.includes(transport);
    const allowedAuth = transport !== "bridge" || command.metadata.authRequirement !== "bridge-sender" || context.bridgeAuthorized !== false;
    await emitSlashEvent(context, "metadata_validated", {
      command: parsed.name,
      canonicalCommand: command.name,
      allowed: allowedTransport && allowedAuth,
      metadata: command.metadata as unknown as Record<string, unknown>,
    });
    if (!allowedTransport) {
      const message = commandUnavailable(command, transport);
      reply(context, message);
      await emitSlashEvent(context, "refused", { command: parsed.name, canonicalCommand: command.name, reason: message });
      return { handled: true, keepInput: false, commandName: command.name };
    }
    if (!allowedAuth) {
      const message = "Bridge sender is not authorized for this slash command.";
      reply(context, message);
      await emitSlashEvent(context, "refused", { command: parsed.name, canonicalCommand: command.name, reason: message });
      return { handled: true, keepInput: false, commandName: command.name };
    }
  }

  await emitSlashEvent(context, "dispatch_started", {
    command: parsed.name,
    canonicalCommand: command?.name ?? parsed.name,
  });
  const result = await dispatchParsedCommand(parsed, context);
  if (!result.handled && transport === "bridge") {
    const message = `Unknown slash command: /${parsed.name}`;
    reply(context, message);
    await emitSlashEvent(context, "refused", { command: parsed.name, canonicalCommand: null, reason: message });
    return { handled: true, keepInput: false };
  }
  await emitSlashEvent(context, "dispatched", {
    command: parsed.name,
    canonicalCommand: result.commandName ?? command?.name ?? null,
    outcome: result.handled ? "handled" : "unhandled",
  });
  return result;
}
