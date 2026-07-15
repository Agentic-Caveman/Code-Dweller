import { describe, expect, test } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { useSessionUiStore } from "../src/stores/sessionUiStore";

const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8").replace(/\r\n/g, "\n");
const appCssSource = readFileSync(new URL("../src/App.css", import.meta.url), "utf8").replace(/\r\n/g, "\n");
const taskBoardStoreSource = readFileSync(new URL("../src/stores/taskBoardStore.ts", import.meta.url), "utf8");
const sessionUiStoreSource = readFileSync(new URL("../src/stores/sessionUiStore.ts", import.meta.url), "utf8");
const chatHistoryStoreSource = readFileSync(new URL("../src/stores/chatHistoryStore.ts", import.meta.url), "utf8");
const modeThemeSource = readFileSync(new URL("../src/lib/modeTheme.ts", import.meta.url), "utf8");
const bootTsSource = readFileSync(new URL("../src/ipc/boot.ts", import.meta.url), "utf8");
const bootRsSource = readFileSync(new URL("../src-tauri/src/boot.rs", import.meta.url), "utf8");
const agentViewportSource = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");
const toolTimelineSource = readFileSync(new URL("../src/components/chat/ToolTimelineBlock.tsx", import.meta.url), "utf8");
const permissionPromptSource = readFileSync(new URL("../src/components/PermissionPrompt.tsx", import.meta.url), "utf8");
const planTasksPanelSource = readFileSync(new URL("../src/components/PlanTasksPanel.tsx", import.meta.url), "utf8");
const activeModelIndicatorSource = readFileSync(new URL("../src/components/ActiveModelIndicator.tsx", import.meta.url), "utf8");
const tauriConfigSource = readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8");
const popMotionSource = readFileSync(new URL("../src/components/ui/PopMotion.tsx", import.meta.url), "utf8");

describe("Phase 0 placeholder convention", () => {
  test("exports the shared placeholder primitive used by inert controls", () => {
    const placeholderPath = new URL("../src/components/ui/Placeholder.tsx", import.meta.url);

    expect(existsSync(placeholderPath)).toBe(true);

    const source = readFileSync(placeholderPath, "utf8");
    expect(source).toContain("export function PlaceholderBadge");
    expect(source).toContain('data-placeholder="true"');
    expect(source).toContain("export function placeholderText");
    expect(source).toContain("PLACEHOLDER");
  });

  test("theme/accent/density controls are wired to preferences while no-think is wired to model support", () => {
    // The settings controls became real (wired to updatePreferences) and dropped
    // their placeholder badge; the wiring assertions below are the live contract.
    expect(appSource).toContain("Theme");
    expect(appSource).toContain("Accent");
    expect(appSource).toContain("Information density");
    // Theme control was removed with light mode; accent + density remain wired.
    expect(appSource).toContain("updatePreferences({ accentColor:");
    expect(appSource).toContain("updatePreferences({ density:");
    expect(appSource).toContain("activeModelStatus.noThink && activeModelStatus.noThink.kind !== \"none\"");
    expect(appSource).toContain("Suppress reasoning");
    expect(appSource).toContain("Reasoning suppressed");
    expect(appSource).toContain("Loaded model does not support reasoning suppression");
    expect(appSource).toContain("if (noThinkSupported) toggleNoThink();");
    expect(appSource).not.toContain("No-think");
    expect(appSource).toContain("opacity-40");
    expect(appSource).not.toContain('data-contrast-valid="true"');
    expect(appSource).not.toContain("data-contrast-target");
  });

  test("no-think sends reasoning suppression through the Tauri inference path", () => {
    const inferenceTsSource = readFileSync(new URL("../src/ipc/inference.ts", import.meta.url), "utf8");
    const inferenceRsSource = readFileSync(new URL("../src-tauri/src/inference.rs", import.meta.url), "utf8");

    expect(chatHistoryStoreSource).toContain("status.noThink && status.noThink.kind !== \"none\"");
    expect(chatHistoryStoreSource).toContain("suppressThinking: noThink && noThinkSupported");
    expect(inferenceTsSource).toContain("suppressThinking?: boolean");
    expect(inferenceTsSource).toContain("NoThinkMechanism");
    expect(inferenceRsSource).toContain("pub suppress_thinking: bool");
    expect(inferenceRsSource).toContain("fn no_think_mechanism_for_route");
    expect(inferenceRsSource).toContain('"chat_template_kwargs"');
  });

  test("browser task fixtures are marked as placeholders in their user-facing descriptions", () => {
    expect(taskBoardStoreSource).toContain("description: `PLACEHOLDER:");
  });
});

describe("Phase 1 truth wiring", () => {
  test("dashboard status is derived from task and streaming state instead of hardcoded copy", () => {
    expect(appSource).not.toContain("Good evening, ${userName}");
    expect(appSource).not.toContain("4 tasks queued");
    expect(appSource).toContain("queuedTaskCount");
    expect(appSource).toContain('task.status === "queued"');
    expect(appSource).toContain("useTaskBoardStore");
    expect(appSource).toContain("isStreaming");
    expect(appSource).toContain("dashboardGreeting");
  });

  test("chat sessions drawer open state lives in the session UI store", () => {
    const before = useSessionUiStore.getState();
    try {
      useSessionUiStore.setState({ openDrawer: null }, false);

      useSessionUiStore.getState().setOpenDrawer("chat");
      expect(useSessionUiStore.getState().openDrawer).toBe("chat");

      useSessionUiStore.getState().toggleOpenDrawer("chat");
      expect(useSessionUiStore.getState().openDrawer).toBeNull();

      expect(sessionUiStoreSource).toContain('openDrawer: "chat" | "tools" | null');
      expect(appSource).not.toContain('useState<"chat" | "tools" | null>');
      expect(appSource).toContain("setOpenDrawer");
      expect(appSource).toContain("toggleOpenDrawer");
    } finally {
      useSessionUiStore.setState(before, true);
    }
  });

  test("existing library links open the chat sessions drawer through shared state", () => {
    expect(appSource).toContain("onRightClick");
    expect(appSource).toContain('setOpenDrawer("chat")');
    expect(appSource).toContain('toggleOpenDrawer("chat")');
    expect(appSource).toContain("data-open-chat-library");
  });

  test("UI preferences include and wire the two half-backed settings", () => {
    for (const field of ["agentViewportOpenByDefault", "autoCompactAt75"]) {
      expect(bootTsSource).toContain(`${field}: boolean`);
      expect(bootTsSource).toContain(`${field}?: boolean`);
      expect(bootRsSource).toContain(field);
    }
    expect(appSource).toContain("updatePreferences");
    expect(appSource).toContain("preferences?.agentViewportOpenByDefault");
    expect(appSource).toContain("preferences?.autoCompactAt75");
    expect(chatHistoryStoreSource).toContain("usePreferencesStore");
    expect(chatHistoryStoreSource).toContain("autoCompactAt75");
    expect(chatHistoryStoreSource).toContain('runCompact("auto")');
  });

  test("Ctrl+N is a wired Windows shortcut for creating a new session", () => {
    expect(appSource).toContain("function useNewSessionShortcut");
    expect(appSource).toContain('event.key.toLowerCase() === "n"');
    expect(appSource).toContain("event.ctrlKey");
    expect(appSource).toContain("createNewSession");
    expect(appSource).toContain("Ctrl+N");
    expect(appSource).not.toContain("⌘N");
  });

  test("context popover compact action calls the existing compact path and can disable safely", () => {
    const popover = appSource.match(/function ContextDetailsPopover\([\s\S]*?\n\}\n\nfunction /)?.[0] ?? "";

    expect(popover).toContain("runCompact");
    expect(popover).toContain("onClick");
    expect(popover).toContain("disabled=");
    expect(popover).toContain("No session messages to compact");
  });
});

describe("Phase 2 token system", () => {
  test("global CSS exposes the requested type, color, surface, and radius tokens", () => {
    expect(appCssSource).toContain("--font-display: 20px");
    expect(appCssSource).toContain("--font-body: 14px");
    expect(appCssSource).toContain("--font-ui: 12px");
    expect(appCssSource).toContain("--font-label: 10.5px");
    expect(appCssSource).toContain("--text-muted: #7b7871");
    expect(appCssSource).toContain("--status-amber: #d9a53a");
    expect(appCssSource).toContain("--glass-bg-faint: rgba(22, 22, 25, 0.30)");
    expect(appCssSource).toContain("--r-sm: 7px");
    expect(appCssSource).toContain("--r-md: 12px");
    expect(appCssSource).toContain("--r-lg: 20px");
    expect(appCssSource).toContain("outline: 2px solid var(--mode-accent)");
  });

  test("legacy camelCase CSS token aliases are removed from the root token block", () => {
    const rootBlock = appCssSource.match(/:root \{[\s\S]*?\n\}/)?.[0] ?? "";

    expect(rootBlock).not.toContain("--bgBase");
    expect(rootBlock).not.toContain("--bgSurface");
    expect(rootBlock).not.toContain("--textMuted");
    expect(rootBlock).not.toContain("--accentGold");
    expect(rootBlock).not.toContain("--glassBg");
  });
});

describe("Phase 3 UI primitives", () => {
  test("shared UI primitive files exist and export the expected APIs", () => {
    const primitiveFiles = [
      ["Button.tsx", "export function Button"],
      ["Chip.tsx", "export function Chip"],
      ["Card.tsx", "export function Card"],
      ["PanelHeader.tsx", "export function PanelHeader"],
      ["Menu.tsx", "export function Menu"],
      ["SessionCard.tsx", "export function SessionCard"],
      ["CodeBlock.tsx", "export const CodeBlock = memo("],
      ["tones.ts", "export const toneVar"],
    ] as const;

    for (const [file, exportName] of primitiveFiles) {
      const primitivePath = new URL(`../src/components/ui/${file}`, import.meta.url);
      expect(existsSync(primitivePath)).toBe(true);
      expect(readFileSync(primitivePath, "utf8")).toContain(exportName);
    }
  });

  test("App consumes the shared primitive layer for common chrome", () => {
    expect(appSource).toContain('from "./components/ui/Button"');
    expect(appSource).toContain('from "./components/ui/Card"');
    expect(appSource).toContain('from "./components/ui/CodeBlock"');
    expect(appSource).toContain('from "./components/ui/Menu"');
    expect(appSource).toContain('from "./components/ui/PanelHeader"');
    expect(appSource).toContain('from "./components/ui/SessionCard"');
    expect(appSource).toContain('from "./components/ui/tones"');
    expect(appSource).toContain("<Button");
    expect(appSource).toContain("<Card");
    expect(appSource).toContain("<CodeBlock");
    expect(appSource).toContain("<Menu");
    expect(appSource).toContain("<PanelHeader");
    expect(appSource).toContain("<SessionCard");
  });
});

describe("Phase 4 mode environment", () => {
  test("central mode theme map owns labels, accents, and behavioral descriptions", () => {
    expect(modeThemeSource).toContain("export const modeTheme");
    expect(modeThemeSource).toContain("direct chat");
    expect(modeThemeSource).toContain("decides per message");
    expect(modeThemeSource).toContain("repo-aware coding agent");
    expect(modeThemeSource).toContain("accentRgb");
    expect(modeThemeSource).toContain("modeNoticeText");
  });

  test("chat surface consumes mode variables and renders visible mode context", () => {
    expect(appCssSource).toContain("--mode-accent");
    expect(appCssSource).toContain("--mode-accent-rgb");
    expect(appSource).toContain('from "./lib/modeTheme"');
    expect(appSource).toContain('data-interaction-mode={interactionMode}');
    expect(appSource).toContain('"--mode-accent": theme.accentVar');
    expect(appSource).toContain('"--mode-accent-rgb": theme.accentRgb');
    expect(appSource).toContain("linear-gradient(90deg,transparent,rgba(var(--mode-accent-rgb),0.55),transparent)");
    expect(appSource).toContain("data-mode-topstrip-chip");
    expect(appSource).toContain("rgba(var(--mode-accent-rgb), 0.07)");
  });

  test("mode changes create a visible mode-tinted system notice", () => {
    expect(chatHistoryStoreSource).toContain("modeNoticeText(nextMode)");
    expect(appSource).not.toContain("messages.filter((message) => !isModeSwitchNotice(message))");
    expect(appSource).toContain("data-chat-system-notice");
    expect(appSource).toContain("text-[var(--mode-accent)]");
    expect(appSource).toContain("border-[rgba(var(--mode-accent-rgb),0.28)]");
  });
});

describe("Phase 5 surface redesigns", () => {
  test("composer controls are grouped and secondary controls live below the composer", () => {
    expect(appSource).toContain('data-composer-cluster="attachments"');
    expect(appSource).toContain('data-composer-cluster="actions"');
    expect(appSource).toContain("<PermissionsChip />");
    expect(appSource).toContain("<WorkspaceRootChip root={workspaceRoot} />");
    expect(appSource).toContain("<ModelPicker />");
    expect(appSource).toContain('data-context-ring="true"');
    expect(appSource).not.toContain(">ctx<");
    expect(appSource).toContain("Current context usage");
  });

  test("the unified viewport status tab is a live dashboard with a raw disclosure and code credibility states", () => {
    expect(agentViewportSource).toContain("data-viewport-status-tab");
    expect(agentViewportSource).toContain("data-status-state-pill");
    expect(agentViewportSource).toContain("Raw status");
    expect(agentViewportSource).toContain("data-status-activity-feed");
    expect(agentViewportSource).toContain("data-status-meters-rail");
    expect(agentViewportSource).toContain("from \"./ui/VirtualizedLineSurface\"");
    expect(agentViewportSource).toContain("<VirtualizedCode");
    expect(agentViewportSource).toContain("READ ONLY");
  });

  test("task board, dashboard, and execution stream replace raw scaffolding copy", () => {
    expect(appSource).toContain("PLACEHOLDER — example task");
    expect(appSource).toContain("queued → running → review → done");
    expect(appSource).toContain("tasks · live");
    expect(appSource).toContain("Active tasks render here · PLACEHOLDER");
    expect(toolTimelineSource).toContain("DETAIL_LABELS");
    expect(toolTimelineSource).toContain("commandPreview: \"command\"");
    expect(toolTimelineSource).toContain("exitCode: \"exit code\"");
    expect(toolTimelineSource).toContain("<summary>Raw</summary>");
    expect(toolTimelineSource).not.toContain("toolName:");
    expect(toolTimelineSource).not.toContain("toolCallId:");
  });

  test("small fixes expose the requested user-facing labels", () => {
    expect(permissionPromptSource).toContain("queuePosition");
    expect(permissionPromptSource).toContain("of {queueTotal}");
    // Role-aware pills (subscription/model-role work) renamed the idle label:
    // the indicator now covers frontier routes too, so "local" was dropped.
    expect(activeModelIndicatorSource).toContain("no model · idle");
    expect(tauriConfigSource).toContain('"title": "Code Dweller"');
  });
});

describe("Phase 6 motion and layout reflow", () => {
  test("popover motion is shared and reduced-motion aware", () => {
    expect(popMotionSource).toContain("export function PopMotion");
    expect(popMotionSource).toContain("useReducedMotion");
    expect(appSource).toContain("AnimatePresence");
    expect(appSource).toContain("<PopMotion");
  });

  test("docked panels exit and chat content reflows around docked panels", () => {
    expect(appSource).toContain("function useChatReflowStyle");
    expect(appSource).toContain("--chat-reflow-left");
    expect(appSource).toContain("--chat-reflow-right");
    expect(appSource).toContain("<AnimatePresence initial={false}>");
    expect(appSource).toContain("exit={mode === \"docked\" ? { x: 24, opacity: 0 } : undefined}");
    expect(appSource).toContain("left-[calc(60px+var(--chat-reflow-left))]");
    expect(appSource).toContain("right-[var(--chat-reflow-right)]");
  });

  test("permission prompt follows the same reflow and width rails as the composer", () => {
    expect(permissionPromptSource).toContain("left-[calc(60px+var(--chat-reflow-left))]");
    expect(permissionPromptSource).toContain("right-[var(--chat-reflow-right)]");
    expect(permissionPromptSource).toContain("px-[clamp(16px,4vw,96px)]");
    expect(permissionPromptSource).toContain("max-w-[760px]");
    expect(permissionPromptSource).toContain("rounded-[var(--r-lg)]");
    expect(permissionPromptSource).toContain("bg-[var(--glass-bg-strong)]");
    expect(permissionPromptSource).not.toContain("left-[calc(60px+min(18vw,360px))]");
  });

  test("plan tasks panel sizes to content and caps at the docked-panel bottom inset", () => {
    expect(planTasksPanelSource).toContain("fixed top-16");
    expect(planTasksPanelSource).toContain("max-h-[calc(100vh-5rem)]");
    expect(planTasksPanelSource).toContain("overflow-hidden rounded-[18px]");
    expect(planTasksPanelSource).toContain("min-h-0 flex-1 overflow-y-auto");
    expect(planTasksPanelSource).not.toContain("fixed bottom-4 top-16");
    expect(planTasksPanelSource).not.toContain("max-h-[calc(100vh-8rem)] overflow-y-auto");
  });

  test("streaming rows show the agent activity indicator and new messages ease in", () => {
    expect(appSource).toContain("<motion.article");
    expect(appSource).toContain("initial={{ opacity: 0, y: 6 }}");
    // The blink caret was replaced by the animated agent indicator: the working
    // frame streams while the reply generates, the idle frame once it settles.
    expect(appSource).toContain("src={working ? agentWorkingGif : agentIdleFrame}");
  });
});
