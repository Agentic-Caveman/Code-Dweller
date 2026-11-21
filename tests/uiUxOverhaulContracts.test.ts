import { describe, expect, test } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { useSessionUiStore } from "../src/stores/sessionUiStore";

const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8").replace(/\r\n/g, "\n");
const appCssSource = readFileSync(new URL("../src/App.css", import.meta.url), "utf8").replace(/\r\n/g, "\n");
const sessionUiStoreSource = readFileSync(new URL("../src/stores/sessionUiStore.ts", import.meta.url), "utf8");
const chatHistoryStoreSource = readFileSync(new URL("../src/stores/chatHistoryStore.ts", import.meta.url), "utf8");
const modeThemeSource = readFileSync(new URL("../src/lib/modeTheme.ts", import.meta.url), "utf8");
const bootTsSource = readFileSync(new URL("../src/ipc/boot.ts", import.meta.url), "utf8");
const bootRsSource = readFileSync(new URL("../src-tauri/src/boot.rs", import.meta.url), "utf8");
const inferenceRsSource = readFileSync(new URL("../src-tauri/src/inference.rs", import.meta.url), "utf8");
const toolTimelineSource = readFileSync(new URL("../src/components/chat/ToolTimelineBlock.tsx", import.meta.url), "utf8");
const permissionPromptSource = readFileSync(new URL("../src/components/PermissionPrompt.tsx", import.meta.url), "utf8");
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

  test("theme/accent/density controls are wired to preferences while no-think only hides reasoning", () => {
    // The settings controls became real (wired to updatePreferences) and dropped
    // their placeholder badge; the wiring assertions below are the live contract.
    expect(appSource).toContain("Theme");
    expect(appSource).toContain("Accent");
    expect(appSource).toContain("Information density");
    // Theme control was removed with light mode; accent + density remain wired.
    expect(appSource).toContain("updatePreferences({ accentColor:");
    expect(appSource).toContain("updatePreferences({ density:");
    // Reasoning suppression is presentation only: always available, never
    // gated on a model, and it removes reasoning rows from the shown timeline.
    expect(appSource).toContain("Hide reasoning in chat");
    expect(appSource).toContain("Reasoning hidden in chat");
    expect(appSource).not.toContain("Load a model to enable reasoning suppression");
    expect(appSource).not.toContain("Loaded model does not support reasoning suppression");
    expect(appSource).not.toContain("noThinkSupported");
    expect(appSource).toContain("withoutReasoning(message.toolTimeline)");
    expect(appSource).not.toContain("No-think");
    expect(appSource).toContain("opacity-40");
    expect(appSource).not.toContain('data-contrast-valid="true"');
    expect(appSource).not.toContain("data-contrast-target");
  });

  test("no-think never reaches generation; only the reasoning selector suppresses thinking", () => {
    const inferenceTsSource = readFileSync(new URL("../src/ipc/inference.ts", import.meta.url), "utf8");
    const inferenceRsSource = readFileSync(new URL("../src-tauri/src/inference.rs", import.meta.url), "utf8");

    // The composer toggle hides reasoning in the chat and is not read by the
    // send path. The per-role reasoning selector (Off on a local
    // boolean-thinking model) is the one thing that suppresses thinking.
    expect(chatHistoryStoreSource).not.toContain("noThinkSupported");
    expect(chatHistoryStoreSource).toContain("let suppressThinking = false;");
    expect(chatHistoryStoreSource).toContain("localReasoning?.thinkingToggle");
    expect(chatHistoryStoreSource).toContain("suppressThinking,");
    expect(inferenceTsSource).toContain("suppressThinking?: boolean");
    expect(inferenceTsSource).toContain("NoThinkMechanism");
    expect(inferenceRsSource).toContain("pub suppress_thinking: bool");
    expect(inferenceRsSource).toContain("fn no_think_mechanism_for_template");
    expect(inferenceRsSource).toContain('"chat_template_kwargs"');
  });

});

describe("Phase 1 truth wiring", () => {
  test("dashboard status is derived from agent-run and streaming state instead of hardcoded copy", () => {
    expect(appSource).not.toContain("Good evening, ${userName}");
    expect(appSource).not.toContain("4 tasks queued");
    expect(appSource).toContain("queuedRunCount");
    expect(appSource).toContain("isActivelyRunningRun(session.run.status)");
    expect(appSource).toContain("useAgentRunStore");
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

      expect(sessionUiStoreSource).toContain('openDrawer: "chat" | null');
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

  test("UI preferences keep auto-compact wiring but no longer auto-open panels", () => {
    for (const field of ["autoCompactAt75"]) {
      expect(bootTsSource).toContain(`${field}: boolean`);
      expect(bootTsSource).toContain(`${field}?: boolean`);
      expect(bootRsSource).toContain(field);
    }
    expect(appSource).toContain("updatePreferences");
    expect(appSource).not.toContain("preferences?.agentViewportOpenByDefault");
    expect(appSource).toContain("preferences?.autoCompactAt75");
    expect(chatHistoryStoreSource).toContain("usePreferencesStore");
    // The renderer no longer decides compaction. Rust owns the threshold and
    // its execution boundary; the chat store only reports live meter data.
    expect(inferenceRsSource).toContain("crate::boot::auto_compact_threshold_percent(paths)");
    expect(chatHistoryStoreSource).not.toContain("onPressureBoundary:");
  });

  test("Ctrl+N is a wired Windows shortcut for creating a new session", () => {
    expect(appSource).toContain("function useNewSessionShortcut");
    expect(appSource).toContain('event.key.toLowerCase() === "n"');
    expect(appSource).toContain("event.ctrlKey");
    expect(appSource).toContain("createNewSession");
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
    // The eight-step scale replaced --font-display/body/ui/label. Each step is
    // a multiple of --ui-scale, which is what makes density resize the whole
    // interface instead of the four tokens almost nothing used to read.
    expect(appCssSource).toContain("--text-micro: calc(12px * var(--ui-scale, 1))");
    expect(appCssSource).toContain("--text-body: calc(16px * var(--ui-scale, 1))");
    expect(appCssSource).toContain("--text-display: calc(32px * var(--ui-scale, 1))");
    expect(appCssSource).not.toContain("--font-body: 14px");
    // The ramp was dimmed off near-white toward the Ayu register. Muted moved
    // only enough to keep the warm cast consistent — it holds the same 4.3:1
    // against the base background it always had, so the least legible text in
    // the app did not get less legible.
    expect(appCssSource).toContain("--text-primary: #b5b1a9");
    expect(appCssSource).toContain("--text-secondary: #938f87");
    expect(appCssSource).toContain("--text-muted: #7f7b73");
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
    expect(appSource).toContain('from "./components/chat/ChatMessageMarkdown"');
    expect(appSource).toContain('from "./components/ui/Menu"');
    expect(appSource).toContain('from "./components/ui/PanelHeader"');
    expect(appSource).toContain('from "./components/ui/SessionCard"');
    expect(appSource).toContain('from "./components/ui/tones"');
    expect(appSource).toContain("<Button");
    expect(appSource).toContain("<Card");
    expect(appSource).toContain("<ChatMessageMarkdown");
    expect(appSource).toContain("<Menu");
    expect(appSource).toContain("<PanelHeader");
    expect(appSource).toContain("<SessionCard");
  });
});


describe("Phase 4 mode environment", () => {
  test("central mode theme map owns labels, accents, and behavioral descriptions", () => {
    expect(modeThemeSource).toContain("export const modeTheme");
    // Three-mode product contract: Chat / Project Automation / Codebase Workflow.
    expect(modeThemeSource).toContain("chat — ask, create, explain");
    expect(modeThemeSource).toContain("project automation — hand off and supervise work");
    expect(modeThemeSource).toContain("codebase workflow — diffs, tests, git, terminal");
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
    expect(appSource).toContain("rgba(var(--mode-accent-rgb), 0.07)");
  });

});

describe("Phase 5 surface redesigns", () => {
  test("composer controls are grouped and secondary controls live below the composer", () => {
    expect(appSource).toContain('data-composer-cluster="attachments"');
    expect(appSource).toContain('data-composer-cluster="actions"');
    expect(appSource).toContain("<PermissionsChip compact=");
    expect(appSource).toContain("<WorkspaceSetupControls");
    expect(appSource).toContain("<ModelPicker compact=");
    expect(appSource).toContain('data-context-ring="true"');
    expect(appSource).not.toContain(">ctx<");
    expect(appSource).toContain("Current context usage");
  });

  test("the unified viewport status tab is a live dashboard with a raw disclosure and code credibility states", () => {
    const codePanelSource = readFileSync(new URL("../src/components/CodePanel.tsx", import.meta.url), "utf8");
    const diffPanelSource = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");
    const agentPanelSource = readFileSync(new URL("../src/components/agents/AgentRunOperationalPanel.tsx", import.meta.url), "utf8");

    expect(codePanelSource).toContain('from "./ui/VirtualizedLineSurface"');
    expect(codePanelSource).toContain("<VirtualizedLineSurface");
    expect(codePanelSource).toContain("Read only");
    expect(diffPanelSource).toContain('data-live-diff-panel="true"');
    expect(agentPanelSource).toContain("Ready for review");
    expect(appSource).not.toContain("AgentViewportPanel");
  });

  test("the execution stream replaces raw scaffolding copy", () => {
    expect(toolTimelineSource).toContain("DETAIL_LABELS");
    expect(toolTimelineSource).toContain("commandPreview: \"command\"");
    expect(toolTimelineSource).toContain("exitCode: \"exit code\"");
    // "Raw" in Code, "Technical details" in the other modes; same disclosure.
    expect(toolTimelineSource).toContain("<summary>{technicalDetailsLabel(context)}</summary>");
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

  test("chat content still reflows to its own insets, with nothing left to dock", () => {
    // The reflow variables outlive the dock: the composer, the permission
    // prompt and the workspace pane all size themselves from them. What is gone
    // is the aside they used to reflow around — panels are workspace surfaces,
    // so nothing floats over the conversation and no dock animates in or out.
    expect(appSource).toContain("function useChatReflowStyle");
    expect(appSource).toContain("--chat-reflow-left");
    expect(appSource).toContain("--chat-reflow-right");
    expect(appSource).toContain('const contentLeft = "var(--chat-reflow-left)"');
    expect(appSource).toContain("style={{ left: contentLeft }}");
    expect(appSource).toContain("right-[var(--chat-reflow-right)]");
    // Shared popover animations are still valid; only legacy dock chrome is gone.
    expect(appSource).not.toContain("<DockedPanel");
  });

  test("permission prompt is scoped to its own re-entrant chat surface", () => {
    // The prompt now reads its owner from the re-entrant ChatSurface store
    // provider rather than crawling the DOM for the closest surface.
    expect(permissionPromptSource).toContain("useChatHistoryStoreForSurface");
    expect(permissionPromptSource).toContain("data-permission-session-id={activeRequest.sessionId}");
    expect(permissionPromptSource).toContain("left-[var(--chat-reflow-left)]");
    expect(permissionPromptSource).toContain("right-[var(--chat-reflow-right)]");
    expect(permissionPromptSource).toContain("px-[clamp(12px,3vw,48px)]");
    expect(permissionPromptSource).toContain("max-w-[760px]");
    expect(permissionPromptSource).toContain("rounded-[var(--r-lg)]");
    expect(permissionPromptSource).toContain("bg-[var(--glass-bg-strong)]");
    expect(permissionPromptSource).toContain('className="absolute');
    expect(permissionPromptSource).not.toContain('className="fixed');
    expect(permissionPromptSource).not.toContain("left-[calc(60px+min(18vw,360px))]");
  });

  test("plan tasks render inside the Workstation, not as a fixed overlay", () => {
    // Three-mode plan §4.7: the checklist is the Workspace's Progress section.
    expect(existsSync(new URL("../src/components/PlanTasksPanel.tsx", import.meta.url))).toBe(false);
    expect(appSource).not.toContain("<PlanTasksPanel");
  });

  test("streaming rows show the agent activity indicator and new messages ease in", () => {
    expect(appSource).toContain("<motion.article");
    expect(appSource).toContain("initial={{ opacity: 0, y: 6 }}");
    // The animated agent (flame) indicator was replaced by the blink caret:
    // it renders only while the reply streams and disappears once it settles.
    expect(appSource).toContain("data-chat-stream-cursor");
    expect(appSource).not.toContain("agentWorkingGif");
  });
});
