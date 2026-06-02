import { motion } from "framer-motion";
import clsx, { type ClassValue } from "clsx";
import {
  useEffect,
  useRef,
  useState,
  type CSSProperties,
  type ClipboardEvent,
  type FormEvent,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
} from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { Prism as SyntaxHighlighter } from "react-syntax-highlighter";
import { oneDark } from "react-syntax-highlighter/dist/esm/styles/prism";
import {
  ArrowUp,
  BookOpen,
  Box,
  Brain,
  Check,
  ClipboardPaste,
  ChevronDown,
  Clock,
  Code2,
  Copy,
  Cpu,
  Diff,
  Eye,
  ExternalLink,
  FileText,
  Folder,
  GitBranch,
  Ghost,
  Grid2X2,
  History,
  Layers,
  Mic,
  PenLine,
  Plus,
  Pencil,
  RefreshCw,
  Search,
  Settings,
  Shield,
  Sparkles,
  MessageCircle,
  Terminal,
  X,
  type LucideIcon,
} from "lucide-react";
import { twMerge } from "tailwind-merge";
import { ChatCompletionVerificationBadge } from "./components/ChatCompletionVerificationBadge";
import { ChatVerificationBadge } from "./components/ChatVerificationBadge";
import { CompactRedesignVerificationBadge } from "./components/CompactRedesignVerificationBadge";
import { CompactVerificationBadge } from "./components/CompactVerificationBadge";
import { ExecutionStreamProbeBadge } from "./components/ExecutionStreamProbeBadge";
import { ErrorNotification } from "./components/ErrorNotification";
import { ErrorVerificationBadge } from "./components/ErrorVerificationBadge";
import { InferenceVerificationBadge } from "./components/InferenceVerificationBadge";
import { IncognitoVerificationBadge } from "./components/IncognitoVerificationBadge";
import { ModelProfileVerificationBadge } from "./components/ModelProfileVerificationBadge";
import { PanelVerificationBadge } from "./components/PanelVerificationBadge";
import { SlashVerificationBadge } from "./components/SlashVerificationBadge";
import { SidecarVerificationBadge } from "./components/SidecarVerificationBadge";
import { SmartPasteRagVerificationBadge } from "./components/SmartPasteRagVerificationBadge";
import { SmartPasteVerificationBadge } from "./components/SmartPasteVerificationBadge";
import { SnapshotVerificationBadge } from "./components/SnapshotVerificationBadge";
import { TauriVerificationBadge } from "./components/TauriVerificationBadge";
import { TaskBoardPatchVerificationBadge } from "./components/TaskBoardPatchVerificationBadge";
import { TaskBoardVerificationBadge } from "./components/TaskBoardVerificationBadge";
import { TokenCounterVerificationBadge } from "./components/TokenCounterVerificationBadge";
import { SessionVerificationBadge } from "./components/SessionVerificationBadge";
import { TokenCounter } from "./components/chat/TokenCounter";
import {
  closePanel,
  detachPanel,
  listenForPanelDockRequests,
  openPanelDocked,
  requestDockFromDetached,
} from "./panels/panelController";
import { PANEL_CONFIG, PANEL_IDS, isPanelId, type PanelId } from "./panels/types";
import {
  dispatchSlashCommand,
  filterSlashCommands,
  type SlashCommandDefinition,
} from "./lib/slashCommands";
import { usePanelStore } from "./stores/panelStore";
import { ensureTaskBoardSubscription, useTaskBoardStore } from "./stores/taskBoardStore";
import {
  SMART_PASTE_NO_MODEL_SUMMARY_ERROR,
  SMART_PASTE_THRESHOLD,
  useChatStore,
  type ChatTimelineMessage,
  type SmartPasteAttachment,
} from "./stores/chatStore";
import type { SessionMetadata } from "./ipc/sessions";
import type { TaskBoardTask, TaskStatus } from "./ipc/taskBoard";
import "./App.css";

type ViewId =
  | "dashboard"
  | "chat"
  | "models"
  | "sessions"
  | "workshop"
  | "drawings"
  | "settings";

type Tone = "cyan" | "blue" | "gold" | "green" | "red" | "amber" | "muted";
type ChatMode = "code" | "agentic" | "caveman";

const cn = (...inputs: ClassValue[]) => twMerge(clsx(inputs));

const toneVar: Record<Tone, string> = {
  cyan: "var(--accent-cyan)",
  blue: "var(--accent-blue)",
  gold: "var(--accent-gold)",
  green: "var(--status-green)",
  red: "var(--status-red)",
  amber: "var(--status-amber)",
  muted: "var(--text-muted)",
};

const verificationFilter = new Set(
  String(import.meta.env.VITE_CODE_DWELLER_VERIFICATION_FILTER ?? "")
    .split(",")
    .map((chunk) => chunk.trim())
    .filter(Boolean),
);

function showVerification(chunk: string): boolean {
  return verificationFilter.size === 0 || verificationFilter.has(chunk);
}

const toneRgb: Record<Tone, string> = {
  cyan: "77, 184, 200",
  blue: "58, 123, 213",
  gold: "201, 168, 76",
  green: "61, 186, 110",
  red: "217, 85, 85",
  amber: "217, 144, 58",
  muted: "61, 90, 122",
};

const toneAlpha = (tone: Tone, alpha: number) => `rgba(${toneRgb[tone]}, ${alpha})`;

const navItems = [
  { id: "dashboard", icon: Grid2X2, label: "Dashboard" },
  { id: "chat", icon: MessageCircle, label: "Chat" },
  { id: "models", icon: Cpu, label: "Model Control Center" },
  { id: "sessions", icon: History, label: "Sessions" },
  { id: "workshop", icon: Layers, label: "Cave Workshop" },
  { id: "drawings", icon: PenLine, label: "Cave Drawings" },
] satisfies Array<{ id: ViewId; icon: LucideIcon; label: string }>;

const chatRailItems = [
  { id: "dashboard", icon: Grid2X2, label: "Dashboard" },
  { id: "chat", icon: MessageCircle, label: "Chat" },
  { id: "models", icon: Cpu, label: "Model Control Center" },
  { id: "tools", icon: Box, label: "Tools" },
  { id: "workshop", icon: Layers, label: "Cave Workshop" },
  { id: "drawings", icon: PenLine, label: "Cave Drawings" },
  { id: "pulse", icon: Sparkles, label: "Pulse" },
  { id: "memory", icon: BookOpen, label: "Memory" },
];

function App() {
  const [activeView, setActiveView] = useStoredView();
  const panelRoute = getDetachedPanelRoute();

  if (panelRoute) {
    return <DetachedPanelShell panelId={panelRoute} />;
  }

  return (
    <main className="relative h-full w-full overflow-hidden bg-[var(--bg-base)] text-[var(--text-primary)]">
      <ErrorNotification />
      {showVerification("T-02") && <ExecutionStreamProbeBadge />}
      {showVerification("T-03") && <ErrorVerificationBadge />}
      {showVerification("T-02b") && <PanelVerificationBadge />}
      {showVerification("T-04") && <SnapshotVerificationBadge />}
      {showVerification("T-05") && <SidecarVerificationBadge />}
      {showVerification("T-05b") && <InferenceVerificationBadge />}
      {showVerification("T-06") && <ModelProfileVerificationBadge />}
      {showVerification("T-07") && <ChatVerificationBadge />}
      {showVerification("T-07b") && <ChatCompletionVerificationBadge />}
      {showVerification("T-08") && <TokenCounterVerificationBadge />}
      {showVerification("T-09") && <SessionVerificationBadge />}
      {showVerification("T-09b") && <IncognitoVerificationBadge />}
      {showVerification("T-10") && <SlashVerificationBadge setActiveView={setActiveView} />}
      {showVerification("T-11") && <SmartPasteVerificationBadge setActiveView={setActiveView} />}
      {showVerification("T-11b") && <SmartPasteRagVerificationBadge setActiveView={setActiveView} />}
      {showVerification("T-12") && <TaskBoardVerificationBadge />}
      {showVerification("T-12b") && <TaskBoardPatchVerificationBadge />}
      {showVerification("T-13") && <CompactVerificationBadge setActiveView={setActiveView} />}
      {showVerification("T-13c") && <CompactRedesignVerificationBadge setActiveView={setActiveView} />}
      {showVerification("T-01b") && <TauriVerificationBadge />}
      {activeView === "chat" ? (
        <ChatSurface setActiveView={setActiveView} />
      ) : (
        <Frame activeView={activeView} setActiveView={setActiveView}>
          <ViewContent view={activeView} setActiveView={setActiveView} />
        </Frame>
      )}
    </main>
  );
}

function getDetachedPanelRoute(): PanelId | null {
  const panel = new URLSearchParams(window.location.search).get("panel");
  return isPanelId(panel) ? panel : null;
}

function useStoredView(): [ViewId, (view: ViewId) => void] {
  const [activeView, setActiveView] = useState<ViewId>("chat");
  return [activeView, setActiveView];
}

function Frame({
  activeView,
  setActiveView,
  children,
}: {
  activeView: ViewId;
  setActiveView: (view: ViewId) => void;
  children: ReactNode;
}) {
  return (
    <div className="relative h-full w-full overflow-hidden bg-[var(--bg-base)]">
      <Ambient />
      <LeftRail activeView={activeView} setActiveView={setActiveView} />
      {children}
    </div>
  );
}

function Ambient() {
  return (
    <div
      aria-hidden
      className="pointer-events-none absolute inset-0"
      style={{
        background:
          "radial-gradient(90% 60% at 50% 110%, rgba(77,184,200,0.06), transparent 60%), radial-gradient(50% 40% at 50% -10%, rgba(58,123,213,0.043), transparent 60%)",
      }}
    />
  );
}

function LeftRail({
  activeView,
  setActiveView,
  chatChrome = false,
  activeDrawer = null,
  onDrawerToggle,
}: {
  activeView: ViewId;
  setActiveView: (view: ViewId) => void;
  chatChrome?: boolean;
  activeDrawer?: "chat" | "tools" | null;
  onDrawerToggle?: (drawer: "chat" | "tools") => void;
}) {
  const items = chatChrome ? chatRailItems : navItems;

  return (
    <aside
      className={cn(
        "absolute bottom-0 left-0 top-0 z-20 flex w-[60px] flex-col items-center border-r border-[var(--glass-border)] bg-[rgba(8,14,24,0.5)] pb-3 pt-3 backdrop-blur-[20px]",
        chatChrome && "z-30",
      )}
    >
      <div className="flex h-12 w-full items-end justify-center">
        <img
          src="/code-dweller-logo.png"
          alt=""
          className="h-14 w-14 object-contain object-bottom brightness-110 drop-shadow-[0_0_14px_rgba(77,184,200,0.55)]"
        />
      </div>
      <div className="h-3.5" />
      <nav className={cn("flex flex-col gap-1", chatChrome && "rail-scroll max-h-[calc(100vh-128px)] overflow-y-auto")}>
        {items.map((item) => {
          const Icon = item.icon;
          const isDrawerItem = chatChrome && (item.id === "chat" || item.id === "tools");
          const isActive =
            item.id === activeView ||
            (chatChrome && item.id === "chat" && !activeDrawer) ||
            (isDrawerItem && activeDrawer === item.id);
          const isRealView = ["dashboard", "chat", "models", "sessions", "workshop", "drawings"].includes(item.id);

          return (
            <button
              key={item.id}
              title={item.label}
              onClick={() => {
                if (isDrawerItem) {
                  onDrawerToggle?.(item.id as "chat" | "tools");
                  return;
                }
                if (isRealView) setActiveView(item.id as ViewId);
              }}
              className={cn(
                "relative flex h-10 w-10 items-center justify-center rounded-[11px] border border-transparent bg-transparent text-[var(--text-muted)] transition",
                "hover:bg-[rgba(77,184,200,0.08)] hover:text-[var(--accent-cyan)]",
                isActive &&
                  "bg-[rgba(77,184,200,0.13)] text-[var(--accent-cyan)] shadow-[inset_0_0_0_1px_rgba(77,184,200,0.27)]",
              )}
            >
              <Icon size={16} strokeWidth={1.7} />
              {isActive && (
                <motion.span
                  layoutId={chatChrome ? "chat-rail-active" : "rail-active"}
                  className="absolute bottom-2 left-[-1px] top-2 w-0.5 rounded-sm bg-[var(--accent-cyan)] shadow-[0_0_8px_var(--accent-cyan)]"
                />
              )}
            </button>
          );
        })}
      </nav>
      <div className="flex-1" />
      <button
        title="Settings"
        onClick={() => setActiveView("settings")}
        className={cn(
          "flex h-10 w-10 items-center justify-center rounded-[11px] bg-transparent text-[var(--text-muted)] transition hover:bg-[rgba(77,184,200,0.08)]",
          activeView === "settings" && "bg-[rgba(77,184,200,0.13)] text-[var(--accent-cyan)]",
        )}
      >
        <Settings size={16} strokeWidth={1.7} />
      </button>
    </aside>
  );
}

function TopStrip({
  title,
  subtitle,
  right,
}: {
  title: string;
  subtitle?: string;
  right?: ReactNode;
}) {
  return (
    <header className="absolute left-[60px] right-0 top-0 z-10 flex h-12 items-center justify-between bg-[rgba(8,14,24,0.35)] px-6 backdrop-blur-[20px]">
      <div className="flex items-center gap-3">
        <span data-session-title={title} className="text-[14.5px] font-semibold tracking-[0.1px] text-[var(--text-primary)]">
          {title}
        </span>
        {subtitle && <span className="mono text-[11px] tracking-[0.4px] text-[var(--dashboard-muted,var(--text-muted))]">{subtitle}</span>}
      </div>
      <div className="flex items-center gap-2.5">{right}</div>
    </header>
  );
}

function ViewContent({
  view,
  setActiveView,
}: {
  view: ViewId;
  setActiveView: (view: ViewId) => void;
}) {
  if (view === "dashboard") return <Dashboard setActiveView={setActiveView} />;
  if (view === "models") return <ModelCenter setActiveView={setActiveView} />;
  if (view === "sessions") return <SessionsView setActiveView={setActiveView} />;
  if (view === "workshop") return <WorkshopView />;
  if (view === "drawings") return <DrawingsView />;
  return <SettingsView />;
}

function StatusDot({ tone = "green", pulse = false, size = 6 }: { tone?: Tone; pulse?: boolean; size?: number }) {
  return (
    <motion.span
      className="inline-block shrink-0 rounded-full"
      animate={pulse ? { opacity: [1, 0.45, 1] } : undefined}
      transition={pulse ? { duration: 2, repeat: Infinity, ease: "easeInOut" } : undefined}
      style={{
        width: size,
        height: size,
        background: toneVar[tone],
        boxShadow: `0 0 ${size}px ${toneVar[tone]}`,
      }}
    />
  );
}

function IncognitoBadge() {
  return (
    <div
      data-chat-incognito-badge
      className="mono flex h-7 items-center gap-1.5 rounded-[7px] border border-[rgba(77,184,200,0.28)] bg-[rgba(77,184,200,0.08)] px-2 text-[10px] font-semibold uppercase tracking-[1px] text-[var(--accent-cyan)]"
    >
      <Ghost size={12} />
      private
    </div>
  );
}

function SectionLabel({ children, tone = "muted" }: { children: ReactNode; tone?: Tone }) {
  return (
    <span
      className="mono text-[10px] font-semibold uppercase tracking-[1.4px]"
      style={{ color: tone === "muted" ? "var(--dashboard-muted, var(--text-muted))" : toneVar[tone] }}
    >
      {children}
    </span>
  );
}

function IconButton({
  icon: Icon,
  title,
  className,
}: {
  icon: LucideIcon;
  title: string;
  className?: string;
}) {
  return (
    <button
      title={title}
      className={cn(
        "flex h-7 w-7 items-center justify-center rounded-lg border border-transparent bg-transparent text-[var(--text-muted)] transition hover:border-[var(--glass-border)] hover:bg-[rgba(255,255,255,0.03)]",
        className,
      )}
    >
      <Icon size={14} strokeWidth={1.7} />
    </button>
  );
}

function GlassPanel({ children, className }: { children: ReactNode; className?: string }) {
  return (
    <section
      className={cn(
        "overflow-hidden rounded-[18px] border border-[var(--glass-border-hi)] bg-[rgba(13,27,46,0.58)] shadow-[0_16px_48px_rgba(0,0,0,0.4),0_0_0_1px_rgba(77,184,200,0.03)] backdrop-blur-[32px]",
        className,
      )}
    >
      {children}
    </section>
  );
}

function ChatSurface({ setActiveView }: { setActiveView: (view: ViewId) => void }) {
  const [showContextDetails, setShowContextDetails] = useState(false);
  const [activeDrawer, setActiveDrawer] = useState<"chat" | "tools" | null>(null);
  const [chatState, setChatState] = useState<"code" | "agentic" | "active" | "empty">("active");
  const sessionTitle = useChatStore((state) => state.sessionTitle);
  const incognito = useChatStore((state) => state.incognito);
  const handleModeChange = (mode: ChatMode) => setChatState(mode === "caveman" ? "active" : mode);

  useEffect(() => {
    if (chatState === "code") void openPanelDocked("viewport");
    if (chatState === "agentic") void openPanelDocked("taskBoard");
  }, [chatState]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let active = true;
    void listenForPanelDockRequests((panelId) => {
      void openPanelDocked(panelId);
    }).then((nextUnlisten) => {
      if (!active) {
        nextUnlisten();
        return;
      }
      unlisten = nextUnlisten;
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  return (
    <div className="relative h-full w-full overflow-hidden bg-[var(--bg-base)]">
      <Ambient />
      <LeftRail
        activeView="chat"
        setActiveView={setActiveView}
        chatChrome
        activeDrawer={activeDrawer}
        onDrawerToggle={(drawer) => setActiveDrawer((current) => (current === drawer ? null : drawer))}
      />
      {activeDrawer === "chat" && <ChatSessionsDrawer onClose={() => setActiveDrawer(null)} />}
      {activeDrawer === "tools" && <ToolsDrawer onClose={() => setActiveDrawer(null)} />}
      <PanelHeaderControls />
      {chatState === "code" ? (
        <>
          <CodeFilesDrawer />
          <CodeDwellerSession />
          <ChatBubble
            variant="code"
            contextOpen={showContextDetails}
            onContextToggle={() => setShowContextDetails((value) => !value)}
            onModeChange={handleModeChange}
            onOpenModelCenter={() => setActiveView("models")}
          />
        </>
      ) : chatState === "agentic" ? (
        <>
          <TopStrip title="wire the agentic toggle" subtitle="· 2 hours ago" />
          <ActiveAgenticCavemanSession />
          <ChatBubble
            variant="agentic"
            contextOpen={showContextDetails}
            onContextToggle={() => setShowContextDetails((value) => !value)}
            onModeChange={handleModeChange}
            onOpenModelCenter={() => setActiveView("models")}
          />
        </>
      ) : chatState === "active" ? (
        <>
          <TopStrip
            title={sessionTitle || "New session"}
            subtitle={incognito ? "· private" : "· active"}
            right={incognito ? <IncognitoBadge /> : undefined}
          />
          <ActiveCavemanSession />
          <ChatBubble
            variant="active"
            contextOpen={showContextDetails}
            onContextToggle={() => setShowContextDetails((value) => !value)}
            onModeChange={handleModeChange}
            onOpenModelCenter={() => setActiveView("models")}
          />
        </>
      ) : (
        <>
          <NewSessionEmptyState />
          <ChatBubble variant="empty" onModeChange={handleModeChange} onOpenModelCenter={() => setActiveView("models")} />
        </>
      )}
      <PanelDockLayer />
    </div>
  );
}

function PanelHeaderControls() {
  const panels = usePanelStore((state) => state.panels);

  return (
    <div
      data-panel-header-controls
      className="absolute right-4 top-3 z-30 flex items-center gap-2 rounded-[10px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.58)] p-1.5 shadow-[0_10px_30px_rgba(0,0,0,0.22)] backdrop-blur-[18px]"
    >
      {PANEL_IDS.map((panelId) => {
        const config = PANEL_CONFIG[panelId];
        const Icon = config.icon;
        const mode = panels[panelId].mode;
        return (
          <button
            key={panelId}
            data-panel-header-button={panelId}
            data-dock-first="true"
            title={`${config.chromeTitle}: dock`}
            onClick={() => void openPanelDocked(panelId)}
            className={cn(
              "mono flex h-8 items-center gap-1.5 rounded-[8px] border px-2.5 text-[10px] font-semibold uppercase tracking-[0.8px] transition",
              mode === "docked"
                ? "border-[rgba(77,184,200,0.32)] bg-[rgba(77,184,200,0.11)] text-[var(--accent-cyan)]"
                : "border-transparent bg-transparent text-[var(--text-secondary)] hover:border-[var(--glass-border-hi)] hover:text-[var(--text-primary)]",
            )}
          >
            <Icon size={12} />
            <span>{config.chromeTitle}</span>
            <span className="text-[var(--text-muted)]">{mode}</span>
          </button>
        );
      })}
    </div>
  );
}

function PanelDockLayer() {
  const panels = usePanelStore((state) => state.panels);
  let rightOffset = 0;

  return (
    <>
      {PANEL_IDS.map((panelId) => {
        if (panels[panelId].mode !== "docked") return null;
        const currentOffset = rightOffset;
        rightOffset += PANEL_CONFIG[panelId].width;
        return <DockedPanel key={panelId} panelId={panelId} rightOffset={currentOffset} />;
      })}
    </>
  );
}

function DockedPanel({ panelId, rightOffset }: { panelId: PanelId; rightOffset: number }) {
  if (panelId === "viewport") return <CodeViewportPanel mode="docked" rightOffset={rightOffset} />;
  if (panelId === "taskBoard") return <TaskBoardDrawer mode="docked" rightOffset={rightOffset} />;
  return <TaskDetailsPanel mode="docked" rightOffset={rightOffset} />;
}

function DetachedPanelShell({ panelId }: { panelId: PanelId }) {
  return (
    <main
      data-detached-panel-shell={panelId}
      className="relative h-full w-full overflow-hidden bg-[var(--bg-base)] text-[var(--text-primary)]"
    >
      <Ambient />
      {panelId === "viewport" && <CodeViewportPanel mode="detached" />}
      {panelId === "taskBoard" && <TaskBoardDrawer mode="detached" />}
      {panelId === "taskDetails" && <TaskDetailsPanel mode="detached" />}
    </main>
  );
}

function PanelChrome({
  panelId,
  mode,
  rightOffset = 0,
  children,
}: {
  panelId: PanelId;
  mode: "docked" | "detached";
  rightOffset?: number;
  children: ReactNode;
}) {
  const config = PANEL_CONFIG[panelId];
  const Icon = config.icon;
  const panelStyle = mode === "docked" ? { right: rightOffset, width: config.width } : undefined;

  return (
    <motion.aside
      data-panel-id={panelId}
      data-panel-mode={mode}
      data-anchored-flex-column={mode === "docked" ? "true" : "false"}
      initial={mode === "docked" ? { x: 26, opacity: 0 } : false}
      animate={mode === "docked" ? { x: 0, opacity: 1 } : undefined}
      transition={{ duration: 0.22, ease: "easeOut" }}
      style={panelStyle}
      className={cn(
        "z-20 flex flex-col overflow-hidden border-l border-[var(--glass-border-hi)] bg-[rgba(20,34,54,0.74)] shadow-[0_20px_48px_rgba(0,0,0,0.34)] backdrop-blur-[34px]",
        mode === "docked" ? "absolute bottom-0 top-12" : "absolute inset-0 border-l-0",
      )}
    >
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] px-4">
        <Icon size={13} style={{ color: toneVar[config.tone] }} />
        <span className="mono min-w-0 flex-1 truncate text-[10px] font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">
          {config.chromeTitle}
        </span>
        {mode === "docked" ? (
          <button
            data-panel-popout={panelId}
            title={`Pop out ${config.chromeTitle}`}
            onClick={() => void detachPanel(panelId)}
            className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--accent-cyan)]"
          >
            <ExternalLink size={13} />
          </button>
        ) : (
          <button
            data-panel-dock={panelId}
            title={`Dock ${config.chromeTitle}`}
            onClick={() => void requestDockFromDetached(panelId)}
            className="mono rounded-[7px] border border-[rgba(77,184,200,0.28)] bg-[rgba(77,184,200,0.08)] px-2 py-1 text-[10px] font-semibold uppercase text-[var(--accent-cyan)]"
          >
            Dock
          </button>
        )}
        <button
          data-panel-close={panelId}
          title={`Close ${config.chromeTitle}`}
          onClick={() => void closePanel(panelId)}
          className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--status-red)]"
        >
          <X size={13} />
        </button>
      </div>
      {children}
    </motion.aside>
  );
}

function CodeFilesDrawer() {
  const files = [
    { name: "paths.rs", delta: "+1", indent: 2, tone: "green", active: true },
    { name: "lib.rs", delta: "+2 -1", indent: 2, tone: "gold" },
    { name: "tauri.conf.json", delta: "+12 -2", indent: 1, tone: "gold" },
    { name: "default.json", delta: "+28", indent: 2, tone: "cyan" },
    { name: "Cargo.toml", indent: 0, tone: "cyan" },
  ] as const;

  return (
    <motion.aside
      initial={{ x: -18, opacity: 0 }}
      animate={{ x: 0, opacity: 1 }}
      transition={{ duration: 0.22, ease: "easeOut" }}
      className="absolute bottom-4 left-[60px] top-4 z-20 flex w-[288px] flex-col overflow-hidden rounded-[18px] border border-[var(--glass-border-hi)] bg-[rgba(20,34,54,0.66)] shadow-[0_22px_52px_rgba(0,0,0,0.44),0_0_0_1px_rgba(201,168,76,0.04)] backdrop-blur-[34px]"
    >
      <div className="flex items-center gap-2 border-b border-[var(--glass-border)] px-4 py-3">
        <Folder size={12} className="text-[var(--accent-cyan)]" />
        <span className="mono text-[10px] font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">code_dweller</span>
        <Search size={13} className="ml-auto text-[var(--text-secondary)]" />
      </div>
      <div className="flex-1 overflow-auto px-3 py-3">
        <TreeFolder label="src-tauri" />
        <TreeFolder label="src" indent={1} />
        {files.map((file) => (
          <FileRow key={file.name} {...file} />
        ))}
        <TreeFolder label="src" />
        <FileRow name="CAVEMAN.md" indent={0} tone="gold" doc />
        <FileRow name="RESEARCH.md" indent={0} tone="gold" doc />
        <FileRow name="CODING.md" indent={0} tone="gold" doc />
        <FileRow name="package.json" indent={0} />
      </div>
      <div className="mono flex items-center gap-2 border-t border-[var(--glass-border)] px-4 py-3 text-[10px] text-[var(--text-secondary)]">
        <GitBranch size={11} />
        <span>main</span>
        <span className="ml-auto text-[var(--status-green)]">+31</span>
        <span className="text-[var(--status-green)]">-31</span>
      </div>
    </motion.aside>
  );
}

function TreeFolder({ label, indent = 0 }: { label: string; indent?: number }) {
  return (
    <div className="mono flex h-7 items-center gap-2 text-[11px] font-semibold text-[var(--text-secondary)]" style={{ paddingLeft: indent * 18 }}>
      <Folder size={11} className="text-[var(--accent-cyan)]" />
      {label}
    </div>
  );
}

function FileRow({
  name,
  delta,
  indent = 0,
  tone = "muted",
  active = false,
  doc = false,
}: {
  name: string;
  delta?: string;
  indent?: number;
  tone?: Tone;
  active?: boolean;
  doc?: boolean;
}) {
  const Icon = doc ? FileText : FileText;
  return (
    <div
      className={cn(
        "mono flex h-7 items-center gap-2 rounded-[6px] px-2 text-[11px] font-semibold",
        active ? "bg-[rgba(77,184,200,0.08)] text-[var(--text-primary)]" : "text-[var(--text-secondary)]",
      )}
      style={{ paddingLeft: 8 + indent * 18 }}
    >
      <Icon size={10} style={{ color: toneVar[tone] }} />
      <span className="min-w-0 flex-1 truncate">{name}</span>
      {delta && <span style={{ color: toneVar[tone] }}>{delta}</span>}
    </div>
  );
}

function CodeDwellerSession() {
  return (
    <section className="absolute bottom-[178px] left-[360px] right-[520px] top-14 z-10 flex justify-center overflow-hidden px-8 pt-5">
      <div className="flex w-full max-w-[720px] flex-col gap-5 overflow-hidden">
        <div className="max-w-[460px] self-end rounded-[14px] bg-[rgba(20,34,54,0.62)] px-4 py-3 text-[13.5px] font-semibold leading-[1.5] text-[var(--text-primary)] shadow-[0_10px_28px_rgba(0,0,0,0.14)]">
          wire the Tauri data-root override and verify the app boots against the run path on disk. don&apos;t touch unrelated code.
        </div>
        <div className="self-stretch overflow-hidden">
          <div className="mb-3 flex items-center gap-2">
            <div className="flex h-4 w-4 items-center justify-center rounded-full border border-[rgba(77,184,200,0.25)] bg-[rgba(77,184,200,0.08)]">
              <StatusDot tone="cyan" size={5} />
            </div>
            <span className="mono text-[9.5px] font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">Lisa</span>
          </div>
          <div className="flex flex-col gap-3 text-[13.5px] font-semibold leading-[1.6] text-[var(--text-primary)]">
            <div className="border-l-2 border-[var(--accent-cyan)] py-2 pl-3">
              <span className="font-extrabold">STEP 1:</span> locate the Tauri path bootstrap and capability surface before I edit anything.
            </div>
            <CodeToolReadBlock />
            <div className="rounded-[10px] border border-[rgba(201,168,76,0.16)] bg-[rgba(201,168,76,0.035)] p-3">
              <div className="mono mb-2 text-[10px] font-semibold uppercase tracking-[1.2px] text-[var(--accent-gold)]">
                &gt; Reasoning · 124 words
              </div>
              <p className="m-0 text-[12.5px] italic leading-[1.65] text-[var(--text-primary)]">
                Two surfaces define the boot boundary: the Rust path bootstrap creates the data structure, and the
                capability manifest limits renderer-originated filesystem access. The fix stays there so the data-root
                override remains a single entry point instead of a scattered path literal.
              </p>
            </div>
            <p className="m-0">Here&apos;s the surgical edit - path bootstrap added, scaffold command removed, no legacy boundary rebuilt.</p>
            <InlineCodeDiff />
          </div>
        </div>
      </div>
    </section>
  );
}

function CodeToolReadBlock() {
  const codeLines = [
    "const DATA_ROOT_ENV: &str = \"CODE_DWELLER_APP_DATA_ROOT\";",
    "const APP_DATA_DIRS: &[&str] = &[",
    "    \"sessions\", \"models\", \"memory\", \"skills\",",
    "    \"snapshots\", \"logs\", \"config\", \"boot\",",
    "];",
    "",
    "let (data_root, source) = match env::var(DATA_ROOT_ENV) {",
    "    Ok(value) if !value.trim().is_empty() => (PathBuf::from(value.trim()), \"env\"),",
    "    _ => (app.path().app_data_dir()?, \"tauri\"),",
    "};",
  ];

  return (
    <div className="overflow-hidden rounded-[10px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.45)]">
      <div className="mono flex items-center gap-2 px-3 py-2 text-[11px] font-semibold text-[var(--text-primary)]">
        <ChevronDown size={10} className="text-[var(--text-secondary)]" />
        Read 1 file
      </div>
      <div className="mx-3 mb-3 rounded-[8px] border border-[var(--glass-border-hi)] bg-[rgba(8,14,24,0.42)] p-3">
        <div className="mono mb-2 flex items-center gap-2 text-[10px]">
          <span className="text-[var(--text-secondary)]">&gt; src-tauri/src/paths.rs</span>
          <span className="ml-auto font-semibold uppercase text-[var(--status-green)]">success</span>
        </div>
        <div className="mono mb-2 text-[9.5px] text-[var(--text-secondary)]">
          Tool: <span className="text-[var(--accent-cyan)]">read_file</span>
          <span className="mx-2">Permission:</span>
          <span className="text-[var(--status-green)]">allowed</span>
        </div>
        <div className="mono mb-2 rounded-[7px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.52)] px-3 py-2 text-[10px] text-[var(--accent-gold)]">
          &quot;path&quot;: &quot;src-tauri/src/paths.rs&quot;
        </div>
        <pre className="mono m-0 max-h-[128px] overflow-hidden rounded-[7px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.58)] p-3 text-[10.5px] leading-[1.55] text-[var(--text-secondary)]">
          {codeLines.join("\n")}
        </pre>
      </div>
      <div className="mono flex items-center justify-between border-t border-[var(--glass-border)] px-3 py-2 text-[10px] text-[var(--text-secondary)]">
        <span>&gt; Audit metadata</span>
        <span className="text-[var(--status-green)]">Success</span>
      </div>
    </div>
  );
}

function InlineCodeDiff() {
  return (
    <div className="overflow-hidden rounded-[10px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.45)]">
      <div className="mono flex items-center gap-2 border-b border-[var(--glass-border)] px-3 py-2 text-[10.5px] font-semibold text-[var(--text-primary)]">
        <Diff size={11} className="text-[var(--accent-gold)]" />
        src-tauri/src/paths.rs
        <span className="ml-auto text-[var(--status-green)]">+1</span>
        <span className="text-[var(--status-red)]">-2</span>
        <button className="rounded-[6px] border border-[rgba(201,168,76,0.32)] bg-[rgba(201,168,76,0.08)] px-2 py-0.5 text-[var(--accent-gold)]">
          Accept
        </button>
      </div>
      <DiffLines compact />
    </div>
  );
}

function CodeViewportPanel({
  mode,
  rightOffset,
}: {
  mode: "docked" | "detached";
  rightOffset?: number;
}) {
  return (
    <PanelChrome panelId="viewport" mode={mode} rightOffset={rightOffset}>
      <div className="flex items-center gap-4 border-b border-[var(--glass-border)] px-4 py-2">
        <ViewportTab active label="Live Diff" badge="+24 -21" />
        <ViewportTab label="Code" icon={Code2} />
        <ViewportTab label="Terminal" icon={Terminal} badge="2" />
        <ViewportTab label="Browser" icon={Eye} />
        <ViewportTab label="Reason" icon={Sparkles} />
        <button className="mono ml-auto rounded-[7px] border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.08)] px-2 py-1 text-[10px] font-semibold uppercase text-[var(--accent-gold)]">
          Accept all
        </button>
      </div>
      <div className="flex-1 overflow-hidden">
        <DiffLines />
      </div>
    </PanelChrome>
  );
}

function ViewportTab({
  label,
  active = false,
  badge,
  icon: Icon,
}: {
  label: string;
  active?: boolean;
  badge?: string;
  icon?: LucideIcon;
}) {
  return (
    <button
      className={cn(
        "mono flex h-8 items-center gap-1.5 border-b-2 text-[10px] font-semibold",
        active ? "border-[var(--accent-cyan)] text-[var(--accent-cyan)]" : "border-transparent text-[var(--text-secondary)]",
      )}
    >
      {Icon && <Icon size={11} />}
      <span>{label}</span>
      {badge && (
        <span className="rounded-[4px] bg-[rgba(77,184,200,0.1)] px-1.5 py-0.5 text-[9px] text-[var(--text-secondary)]">
          {badge}
        </span>
      )}
    </button>
  );
}

function DiffLines({ compact = false }: { compact?: boolean }) {
  const rows = [
    { line: "374", kind: "ctx", text: "" },
    { line: "375", kind: "rem", text: "fn greet(name: &str) -> String {" },
    { line: "376", kind: "ctx", text: "" },
    { line: "375", kind: "add", text: "mod paths;" },
    { line: "377", kind: "rem", text: "format!(\"Hello, {}!\", name)" },
    { line: "378", kind: "ctx", text: "tauri::Builder::default()" },
    { line: "379", kind: "ctx", text: "    .plugin(tauri_plugin_shell::init())" },
    { line: "762", kind: "ctx", text: "this.emitFrontierCost();" },
    { line: "765", kind: "add", text: "let paths = paths::CodeDwellerPaths::resolve(app.handle())?;" },
    { line: "766", kind: "add", text: "paths.bootstrap()?;" },
    { line: "767", kind: "add", text: "app.manage(paths);" },
  ] as const;

  return (
    <div className={cn("mono overflow-hidden text-[10.5px] leading-[1.65]", compact ? "max-h-[128px]" : "h-full overflow-auto py-2")}>
      {rows.map((row, index) => (
        <div
          key={`${row.line}-${index}`}
          className={cn(
            "grid grid-cols-[42px_1fr] gap-2 px-3",
            row.kind === "add" && "bg-[rgba(61,186,110,0.12)] text-[rgba(184,235,204,0.86)]",
            row.kind === "rem" && "bg-[rgba(217,85,85,0.12)] text-[rgba(244,177,177,0.86)]",
            row.kind === "ctx" && "text-[var(--text-muted)]",
          )}
        >
          <span className="select-none text-right text-[var(--text-muted)]">{row.line}</span>
          <span className="min-w-0 truncate">
            {row.kind === "add" ? "+ " : row.kind === "rem" ? "- " : "  "}
            {row.text}
          </span>
        </div>
      ))}
    </div>
  );
}

function ActiveAgenticCavemanSession() {
  return (
    <section className="absolute bottom-[178px] left-[60px] right-[360px] top-14 z-10 flex justify-center overflow-hidden px-8 pt-5">
      <div className="flex w-full max-w-[720px] flex-col gap-7 overflow-hidden">
        <div className="max-w-[460px] self-end rounded-[14px] bg-[rgba(20,34,54,0.62)] px-4 py-3 text-[13.5px] font-semibold leading-[1.5] text-[var(--text-primary)] shadow-[0_10px_28px_rgba(0,0,0,0.14)]">
          ok this is getting tangled. break it into actual tasks so i can follow along - the agentic toggle, the planning
          skill gate, then verify on disk.
        </div>
        <div className="self-stretch">
          <div className="mb-3 flex items-center gap-2">
            <div className="flex h-4 w-4 items-center justify-center rounded-full border border-[rgba(77,184,200,0.25)] bg-[rgba(77,184,200,0.08)]">
              <StatusDot tone="cyan" size={5} />
            </div>
            <span className="mono text-[9.5px] font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">Lisa</span>
          </div>
          <div className="flex flex-col gap-3 text-[13.5px] font-semibold leading-[1.65] text-[var(--text-primary)]">
            <p className="m-0">
              Three discrete tasks on the board. Phase 1 is the gate on send-path. Before I patch anything I want to
              walk the command registration graph so I know exactly what touches the Tauri backend.
            </p>
            <div className="border-l-2 border-[var(--accent-cyan)] py-2 pl-3">
              Now <span className="font-extrabold">STEP 3:</span> searching for registered Tauri commands across all files. Let me
              search each backend module individually since command handlers define the app boundary.
            </div>
            <AgenticToolReadBlock />
            <div className="border-l-2 border-[rgba(201,168,76,0.42)] py-2 pl-3 text-[var(--text-secondary)]">
              File too large for one read per methodology rules. Let me use `search_files` instead since we&apos;re
              searching for a pattern.
            </div>
            <div className="rounded-[10px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.42)] px-3 py-2">
              <span className="mono text-[11px] text-[var(--text-primary)]">&gt; Searched 1 location</span>
              <span className="mono ml-2 text-[10px] text-[var(--text-secondary)]">- &quot;generate_handler&quot;</span>
            </div>
            <p className="m-0">Truncated - let me collect the remaining Tauri command registrations from each module file.</p>
          </div>
        </div>
      </div>
    </section>
  );
}

function filterSessions(sessions: SessionMetadata[], query: string): SessionMetadata[] {
  const normalized = query.trim().toLowerCase();
  if (!normalized) return sessions;
  return sessions.filter((session) =>
    [session.title, session.preview, session.updatedAt, String(session.messageCount)]
      .join(" ")
      .toLowerCase()
      .includes(normalized),
  );
}

function formatSessionTimestamp(value: string): string {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "unknown";
  const diffMs = Date.now() - date.getTime();
  const minutes = Math.floor(diffMs / 60_000);
  if (minutes < 1) return "now";
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h`;
  const days = Math.floor(hours / 24);
  if (days < 7) return `${days}d`;
  return date.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

function formatSessionTokenCount(tokens: number): string {
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 1_000) return `${(tokens / 1_000).toFixed(1)}k`;
  return String(tokens);
}

function formatSessionMeta(session: SessionMetadata): string {
  const messageLabel = session.messageCount === 1 ? "msg" : "msgs";
  return `${session.messageCount} ${messageLabel} · ${formatSessionTokenCount(session.tokenCount)} tokens`;
}

function ChatSessionsDrawer({ onClose }: { onClose: () => void }) {
  const activeSessionId = useChatStore((state) => state.sessionId);
  const refreshToken = useChatStore((state) => state.sessionListRefreshToken);
  const createNewSession = useChatStore((state) => state.createNewSession);
  const loadSessionById = useChatStore((state) => state.loadSessionById);
  const deleteSessionById = useChatStore((state) => state.deleteSessionById);
  const listSessions = useChatStore((state) => state.listSessions);
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);
  const [query, setQuery] = useState("");

  useEffect(() => {
    let cancelled = false;
    void listSessions().then((nextSessions) => {
      if (!cancelled) setSessions(nextSessions);
    });
    return () => {
      cancelled = true;
    };
  }, [listSessions, refreshToken]);

  const filtered = filterSessions(sessions, query);

  const handleNewSession = async () => {
    await createNewSession();
    setSessions(await listSessions());
    onClose();
  };

  const handleLoad = async (sessionId: string) => {
    await loadSessionById(sessionId);
    onClose();
  };

  const handleDelete = async (session: SessionMetadata, event: MouseEvent<HTMLButtonElement>) => {
    event.stopPropagation();
    if (!window.confirm(`Delete session "${session.title}"?`)) return;
    await deleteSessionById(session.sessionId);
    setSessions(await listSessions());
  };

  return (
    <motion.aside
      initial={{ x: -22, opacity: 0 }}
      animate={{ x: 0, opacity: 1 }}
      transition={{ duration: 0.2, ease: "easeOut" }}
      data-session-sidebar="chat"
      className="absolute bottom-4 left-[76px] top-4 z-40 flex w-[480px] flex-col overflow-hidden rounded-[22px] border border-[var(--glass-border-hi)] bg-[rgba(20,34,54,0.78)] shadow-[0_20px_52px_rgba(0,0,0,0.48),0_0_0_1px_rgba(77,184,200,0.05)] backdrop-blur-[36px]"
    >
      <div className="flex items-center gap-3 border-b border-[var(--glass-border)] px-5 py-5">
        <MessageCircle size={15} className="text-[var(--accent-cyan)]" />
        <span className="mono text-[12px] font-semibold uppercase tracking-[4px] text-[var(--text-secondary)]">Chat Sessions</span>
        <button title="Close chat sessions" onClick={onClose} className="ml-auto text-[var(--text-secondary)] hover:text-[var(--accent-cyan)]">
          <X size={18} />
        </button>
      </div>
      <div className="flex-1 overflow-auto px-4 py-4">
        <button
          onClick={handleNewSession}
          data-session-new
          className="mb-5 flex w-full items-center gap-4 rounded-[14px] border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.04)] px-4 py-3 text-left"
        >
          <span className="flex h-10 w-10 items-center justify-center rounded-[10px] border border-[rgba(201,168,76,0.35)] bg-[rgba(201,168,76,0.1)] text-[var(--accent-gold)]">
            <Plus size={18} />
          </span>
          <span className="text-[18px] font-extrabold text-[var(--text-primary)]">New Session</span>
          <span className="mono ml-auto text-[12px] text-[var(--text-secondary)]">⌘N</span>
        </button>
        <SectionLabel>Recent</SectionLabel>
        <div className="mt-3 mb-3 flex items-center rounded-[11px] border border-[rgba(148,176,212,0.35)] bg-[rgba(8,14,24,0.28)] px-4 py-2.5">
          <Search size={15} className="text-[var(--text-secondary)]" />
          <input
            value={query}
            onChange={(event) => setQuery(event.currentTarget.value)}
            placeholder="filter sessions..."
            className="mono ml-3 min-w-0 flex-1 border-0 bg-transparent text-[13px] tracking-[1.1px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-secondary)]"
          />
        </div>
        <div className="flex flex-col gap-1.5" data-session-list="drawer">
          {filtered.map((session) => (
            <button
              key={session.sessionId}
              onClick={() => void handleLoad(session.sessionId)}
              data-session-row
              data-session-id={session.sessionId}
              data-session-title={session.title}
              data-session-updated-at={session.updatedAt}
              data-active={session.sessionId === activeSessionId}
              className={cn(
                "group flex items-start gap-4 rounded-[12px] px-4 py-3 text-left transition hover:bg-[rgba(77,184,200,0.06)]",
                session.sessionId === activeSessionId && "bg-[rgba(77,184,200,0.07)]",
              )}
            >
              <StatusDot tone={session.sessionId === activeSessionId ? "cyan" : "muted"} size={7} />
              <span className="min-w-0 flex-1">
                <span className="block truncate text-[17px] font-semibold text-[var(--text-primary)]">{session.title}</span>
                <span className="mono mt-1 block truncate text-[12px] tracking-[1.2px] text-[var(--text-secondary)]">
                  {formatSessionMeta(session)}
                </span>
              </span>
              <span title={session.updatedAt} className="mono mt-0.5 shrink-0 text-[10px] text-[var(--text-muted)]">
                {formatSessionTimestamp(session.updatedAt)}
              </span>
              <span
                role="button"
                tabIndex={0}
                title="Delete session"
                data-session-delete
                data-requires-confirmation="true"
                onClick={(event) => void handleDelete(session, event as unknown as MouseEvent<HTMLButtonElement>)}
                onKeyDown={(event) => {
                  if (event.key === "Enter" || event.key === " ") {
                    void handleDelete(session, event as unknown as MouseEvent<HTMLButtonElement>);
                  }
                }}
                className="ml-1 flex h-7 w-7 shrink-0 items-center justify-center rounded-[7px] text-[var(--text-muted)] opacity-0 transition hover:bg-[rgba(255,91,91,0.12)] hover:text-[var(--status-red)] group-hover:opacity-100"
              >
                <X size={13} />
              </span>
            </button>
          ))}
          {filtered.length === 0 && (
            <div className="mono rounded-[10px] border border-[var(--glass-border)] px-4 py-5 text-center text-[12px] tracking-[1px] text-[var(--text-secondary)]">
              No sessions found
            </div>
          )}
        </div>
      </div>
      <div className="mono flex items-center border-t border-[var(--glass-border)] px-5 py-4 text-[13px] tracking-[1.4px] text-[var(--text-secondary)]">
        <History size={14} className="mr-3" />
        {sessions.length} sessions
        <span className="ml-auto">library -&gt;</span>
      </div>
    </motion.aside>
  );
}

function ToolsDrawer({ onClose }: { onClose: () => void }) {
  const tools = [
    { icon: Eye, title: "Viewport", meta: "live diff · preview · logs · terminal", keyHint: "⌘\\", tone: "gold" },
    { icon: Grid2X2, title: "Task Board", meta: "agentic queue · phases · pulse runs", keyHint: "⌘B", tone: "blue" },
    { icon: Terminal, title: "Terminal", meta: "wsl bash · pinned to cave dir", keyHint: "⌘`", tone: "cyan" },
    { icon: History, title: "History", meta: "tool calls · permission grants", keyHint: "⌘H", tone: "muted" },
  ] as const;

  return (
    <motion.aside
      initial={{ x: -22, opacity: 0 }}
      animate={{ x: 0, opacity: 1 }}
      transition={{ duration: 0.2, ease: "easeOut" }}
      className="absolute left-[76px] top-6 z-40 flex w-[480px] flex-col overflow-hidden rounded-[22px] border border-[var(--glass-border-hi)] bg-[rgba(20,34,54,0.82)] shadow-[0_20px_52px_rgba(0,0,0,0.48),0_0_0_1px_rgba(77,184,200,0.05)] backdrop-blur-[36px]"
    >
      <div className="flex items-center gap-3 border-b border-[var(--glass-border)] px-5 py-5">
        <Box size={15} className="text-[var(--accent-cyan)]" />
        <span className="mono text-[12px] font-semibold uppercase tracking-[4px] text-[var(--text-secondary)]">Tools</span>
        <button title="Close tools" onClick={onClose} className="ml-auto text-[var(--text-secondary)] hover:text-[var(--accent-cyan)]">
          <X size={18} />
        </button>
      </div>
      <div className="flex flex-col gap-6 px-8 py-8">
        {tools.map((tool) => {
          const Icon = tool.icon;
          return (
            <button key={tool.title} className="flex items-center gap-5 text-left">
              <span
                className="flex h-12 w-12 shrink-0 items-center justify-center rounded-[13px] border"
                style={{ borderColor: toneAlpha(tool.tone as Tone, 0.28), background: toneAlpha(tool.tone as Tone, 0.08), color: toneVar[tool.tone as Tone] }}
              >
                <Icon size={18} />
              </span>
              <span className="min-w-0">
                <span className="block text-[18px] font-extrabold text-[var(--text-primary)]">{tool.title}</span>
                <span className="mono mt-1 block text-[13px] leading-[1.35] tracking-[1.2px] text-[var(--text-secondary)]">{tool.meta}</span>
              </span>
              <span className="mono ml-auto text-[12px] text-[var(--text-secondary)]">{tool.keyHint}</span>
            </button>
          );
        })}
      </div>
      <div className="mono border-t border-[var(--glass-border)] px-5 py-4 text-[13px] tracking-[1.4px] text-[var(--text-secondary)]">
        opens in the right panel · stacks if both
      </div>
    </motion.aside>
  );
}

function AgenticToolReadBlock() {
  const codeLines = [
    "mod paths;",
    "",
    "use tauri::Manager;",
    "",
    "pub fn run() {",
    "    tauri::Builder::default()",
    "        .plugin(tauri_plugin_fs::init())",
    "        .plugin(tauri_plugin_shell::init())",
  ];

  return (
    <div className="overflow-hidden rounded-[10px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.45)]">
      <div className="mono flex items-center gap-2 px-3 py-2 text-[11px] font-semibold text-[var(--text-primary)]">
        <ChevronDown size={10} className="text-[var(--text-secondary)]" />
        Read 1 file
      </div>
      <div className="mx-3 mb-3 rounded-[8px] border border-[var(--glass-border-hi)] bg-[rgba(8,14,24,0.42)] p-3">
        <div className="mono mb-2 flex items-center gap-2 text-[10px]">
          <span className="text-[var(--text-secondary)]">&gt; E:\code_dweller\src-tauri\src\lib.rs</span>
          <span className="ml-auto font-semibold uppercase text-[var(--status-green)]">success</span>
        </div>
        <div className="mono mb-2 text-[9.5px] text-[var(--text-secondary)]">
          Tool: <span className="text-[var(--accent-cyan)]">read_file</span>
          <span className="mx-2">Permission:</span>
          <span className="text-[var(--status-green)]">allowed</span>
        </div>
        <div className="mono mb-2 rounded-[7px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.52)] px-3 py-2 text-[10px] text-[var(--accent-gold)]">
          &quot;path&quot;: &quot;E:\\code_dweller\\src-tauri\\src\\lib.rs&quot;
        </div>
        <pre className="mono m-0 max-h-[178px] overflow-hidden rounded-[7px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.58)] p-3 text-[10.5px] leading-[1.55] text-[var(--text-secondary)]">
          {codeLines.join("\n")}
        </pre>
      </div>
      <div className="mono flex items-center justify-between border-t border-[var(--glass-border)] px-3 py-2 text-[10px] text-[var(--text-secondary)]">
        <span>&gt; Audit metadata</span>
        <span className="text-[var(--status-green)]">Success</span>
      </div>
    </div>
  );
}

const taskStatusMeta: Record<TaskStatus, { label: string; tone: Tone }> = {
  queued: { label: "QUEUED", tone: "blue" },
  active: { label: "ACTIVE", tone: "green" },
  delegated: { label: "DELEGATED", tone: "cyan" },
  needs_planning_review: { label: "PLANNING REVIEW", tone: "gold" },
  pending_agent_review: { label: "AGENT REVIEW", tone: "gold" },
  failed_pending_review: { label: "FAILURE REVIEW", tone: "red" },
  pending_user_review: { label: "USER REVIEW", tone: "amber" },
  completed: { label: "COMPLETED", tone: "green" },
  failed: { label: "FAILED", tone: "red" },
  cancelled: { label: "CANCELLED", tone: "muted" },
};

function isTerminalTaskStatus(status: TaskStatus): boolean {
  return status === "completed" || status === "failed" || status === "cancelled";
}

function taskStatusOrder(status: TaskStatus): number {
  return [
    "active",
    "delegated",
    "queued",
    "needs_planning_review",
    "pending_agent_review",
    "failed_pending_review",
    "pending_user_review",
    "completed",
    "failed",
    "cancelled",
  ].indexOf(status);
}

type NormalizedTaskObservation =
  | { kind: "reasoning-group"; key: string; content: string; count: number }
  | { kind: "tool-pair"; key: string; command: Record<string, unknown>; tool: Record<string, unknown> }
  | { kind: "event"; key: string; event: Record<string, unknown> };

function asRecord(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : {};
}

function stringValue(value: unknown): string {
  return typeof value === "string" ? value : "";
}

function stableObservationKey(value: unknown, index: number): string {
  const text = JSON.stringify(value) || String(value);
  let hash = 2166136261;
  for (let i = 0; i < text.length; i += 1) {
    hash ^= text.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return `observation-${index}-${(hash >>> 0).toString(36)}`;
}

function compactObservationText(value: unknown, max = 520): string {
  const text = typeof value === "string" ? value : JSON.stringify(value, null, 2);
  const compact = String(text ?? "").replace(/\s+/g, " ").trim();
  return compact.length > max ? `${compact.slice(0, max - 14)}...[truncated]` : compact;
}

function isRunCommandTool(record: Record<string, unknown>, command: string): boolean {
  if (record.type !== "toolExecuted") return false;
  if (stringValue(record.toolName) !== "run_command") return false;
  return stringValue(asRecord(record.input).command) === command;
}

function normalizeTaskObservations(observations: unknown[]): NormalizedTaskObservation[] {
  const normalized: NormalizedTaskObservation[] = [];
  for (let index = 0; index < observations.length; index += 1) {
    const record = asRecord(observations[index]);
    if (record.type === "reasoningStep") {
      const start = index;
      const pieces: string[] = [];
      while (index < observations.length) {
        const next = asRecord(observations[index]);
        if (next.type !== "reasoningStep") break;
        pieces.push(stringValue(next.content));
        index += 1;
      }
      index -= 1;
      normalized.push({
        kind: "reasoning-group",
        key: `reasoning-${start}-${index}`,
        content: pieces.join("").trim(),
        count: pieces.length,
      });
      continue;
    }

    if (record.type === "commandRan") {
      const command = stringValue(record.command);
      const next = asRecord(observations[index + 1]);
      const afterNext = asRecord(observations[index + 2]);
      if (
        command &&
        stringValue(record.status) === "running" &&
        next.type === "commandRan" &&
        stringValue(next.command) === command &&
        isRunCommandTool(afterNext, command)
      ) {
        normalized.push({
          kind: "tool-pair",
          key: `tool-pair-${index}`,
          command: next,
          tool: afterNext,
        });
        index += 2;
        continue;
      }
      if (command && isRunCommandTool(next, command)) {
        normalized.push({
          kind: "tool-pair",
          key: `tool-pair-${index}`,
          command: record,
          tool: next,
        });
        index += 1;
        continue;
      }
    }

    normalized.push({ kind: "event", key: stableObservationKey(record, index), event: record });
  }
  return normalized;
}

function TaskBoardDrawer({
  mode,
  rightOffset,
}: {
  mode: "docked" | "detached";
  rightOffset?: number;
}) {
  const tasks = useTaskBoardStore((state) => state.tasks);
  const bindings = useTaskBoardStore((state) => state.bindings);
  const loading = useTaskBoardStore((state) => state.loading);
  const lastError = useTaskBoardStore((state) => state.lastError);
  const createTask = useTaskBoardStore((state) => state.createTask);
  const sortedTasks = [...tasks].sort((left, right) => {
    const order = taskStatusOrder(left.status) - taskStatusOrder(right.status);
    return order === 0 ? left.created.localeCompare(right.created) : order;
  });
  const sections: Array<{ id: string; label: string; statuses: TaskStatus[]; empty: string }> = [
    { id: "active", label: "Active", statuses: ["active"], empty: "No active task." },
    { id: "queued", label: "Queued", statuses: ["queued"], empty: "Queue empty." },
    { id: "delegated", label: "Delegated", statuses: ["delegated"], empty: "No delegated tasks." },
    {
      id: "needs_planning_review",
      label: "Planning Review",
      statuses: ["needs_planning_review"],
      empty: "No plans awaiting review.",
    },
    {
      id: "pending_agent_review",
      label: "Pending Agent Review",
      statuses: ["pending_agent_review"],
      empty: "No tasks awaiting agent review.",
    },
    {
      id: "failed_pending_review",
      label: "Failure Review",
      statuses: ["failed_pending_review"],
      empty: "No failed tasks awaiting review.",
    },
    {
      id: "pending_user_review",
      label: "Pending User Review",
      statuses: ["pending_user_review"],
      empty: "No tasks awaiting your review.",
    },
    {
      id: "terminal",
      label: "Completed / Failed / Cancelled",
      statuses: ["completed", "failed", "cancelled"],
      empty: "No terminal tasks.",
    },
  ];

  useEffect(() => {
    ensureTaskBoardSubscription();
  }, []);

  const handleCreate = async () => {
    await createTask({
      description: "New task board item",
      status: "queued",
      source: "user-direct",
      priority: "normal",
    });
  };

  return (
    <PanelChrome panelId="taskBoard" mode={mode} rightOffset={rightOffset}>
      <div className="flex h-10 items-center gap-2 border-b border-[var(--glass-border)] px-4">
        <span className="mono text-[10px] font-semibold uppercase tracking-[1.5px] text-[var(--text-secondary)]">
          Tasks
        </span>
        <span
          data-task-board-binding-count={Object.values(bindings.byAgent).filter(Boolean).length}
          className="mono ml-auto text-[9px] text-[var(--text-muted)]"
        >
          {Object.values(bindings.byAgent).filter(Boolean).length} bound
        </span>
        <button title="Add task" onClick={() => void handleCreate()} className="text-[var(--text-secondary)] hover:text-[var(--accent-cyan)]">
          <Plus size={13} />
        </button>
      </div>
      <div data-task-board-list className="flex flex-1 flex-col gap-2 overflow-auto p-2.5">
        {loading && tasks.length === 0 ? (
          <div className="mono rounded-[8px] border border-[var(--glass-border)] px-3 py-3 text-[10px] text-[var(--text-secondary)]">
            loading tasks
          </div>
        ) : sortedTasks.length === 0 ? (
          <div className="rounded-[8px] border border-[var(--glass-border)] bg-[rgba(13,27,46,0.42)] px-3 py-3 text-[12px] font-semibold text-[var(--text-secondary)]">
            No tasks queued.
          </div>
        ) : (
          sections.map((section) => {
            const sectionTasks = sortedTasks.filter((task) => section.statuses.includes(task.status));
            return (
              <section key={section.id} data-task-section={section.id} className="flex flex-col gap-1.5">
                <div className="mono flex items-center justify-between px-1 text-[9px] font-semibold uppercase tracking-[1.4px] text-[var(--text-muted)]">
                  <span>{section.label}</span>
                  <span>{sectionTasks.length}</span>
                </div>
                {sectionTasks.length === 0 ? (
                  <div className="rounded-[7px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.24)] px-3 py-2 text-[10.5px] font-semibold text-[var(--text-secondary)]">
                    {section.empty}
                  </div>
                ) : (
                  sectionTasks.map((task) => <TaskBoardCard key={task.taskId} task={task} />)
                )}
              </section>
            );
          })
        )}
        {lastError && <div className="text-[10px] font-semibold text-[var(--status-red)]">{lastError}</div>}
      </div>
      <div className="border-t border-[var(--glass-border)] px-4 py-3">
        <div className="mono mb-2 flex items-center justify-between text-[9.5px] font-semibold tracking-[1.6px] text-[var(--text-secondary)]">
          <span className="uppercase">Reactive via Tauri events</span>
          <span>{tasks.length} tasks</span>
        </div>
        <div className="h-1 overflow-hidden rounded-sm bg-[rgba(255,255,255,0.06)]">
          <div className="h-full rounded-sm bg-[var(--accent-blue)] shadow-[0_0_8px_rgba(58,123,213,0.45)]" style={{ width: `${Math.min(100, tasks.length * 10)}%` }} />
        </div>
      </div>
    </PanelChrome>
  );
}

function TaskBoardCard({ task }: { task: TaskBoardTask }) {
  const [open, setOpen] = useState(false);
  const removeTask = useTaskBoardStore((state) => state.removeTask);
  const verifyTask = useTaskBoardStore((state) => state.verifyTask);
  const rejectTask = useTaskBoardStore((state) => state.rejectTask);
  const meta = taskStatusMeta[task.status];
  const active = task.status === "active" || task.status === "delegated";
  const showReviewActions = task.status === "pending_user_review";

  return (
    <>
    <div
      data-task-card
      data-task-id={task.taskId}
      data-task-status={task.status}
      className={cn(
        "rounded-[10px] border px-3 py-3",
        active
          ? "border-[rgba(58,123,213,0.32)] bg-[rgba(58,123,213,0.1)]"
          : "border-[var(--glass-border)] bg-[rgba(13,27,46,0.42)]",
      )}
    >
      <div className="mb-2 flex items-center gap-2">
        <StatusDot tone={meta.tone} pulse={active} size={5} />
        {task.status === "active" && (
          <span
            data-active-task-dot="true"
            className="h-2 w-2 rounded-full bg-[var(--accent-cyan)] shadow-[0_0_10px_rgba(77,184,200,0.75)]"
          />
        )}
        <span className="mono min-w-0 flex-1 truncate text-[10px] font-semibold tracking-[1px] text-[var(--text-secondary)]">{task.taskId}</span>
        <span className={cn("mono text-[8.5px] font-semibold uppercase tracking-[1px]", active ? "text-[var(--accent-blue)]" : "text-[var(--text-secondary)]")}>
          {meta.label}
        </span>
      </div>
      <div data-task-title className="line-clamp-2 text-[12px] font-semibold leading-[1.35] text-[var(--text-primary)]">{task.description}</div>
      <div className="mt-2 flex items-center gap-2">
        <span className="mono min-w-0 flex-1 truncate text-[9.5px] font-semibold tracking-[0.5px] text-[var(--text-secondary)]">
          {task.assignedAgent ? `${task.assignedAgent} · ` : ""}
          {new Date(task.created).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}
        </span>
        <button
          type="button"
          title="Task activity"
          data-task-activity-button
          onClick={() => setOpen(true)}
          className="relative flex h-6 w-6 items-center justify-center rounded-[6px] border border-[var(--glass-border)] text-[var(--text-secondary)] hover:text-[var(--accent-cyan)]"
        >
          <History size={12} />
          {task.hasUnreadActivity && (
            <span
              data-task-activity-dot="true"
              className="absolute right-0.5 top-0.5 h-1.5 w-1.5 rounded-full bg-[var(--status-amber)] shadow-[0_0_8px_rgba(217,144,58,0.75)]"
            />
          )}
        </button>
        {showReviewActions && (
          <>
            <button
              type="button"
              title="Verify task"
              data-task-verify-button
              onClick={() => void verifyTask(task.taskId)}
              className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[rgba(61,186,110,0.3)] text-[var(--status-green)] hover:bg-[rgba(61,186,110,0.08)]"
            >
              <Check size={12} />
            </button>
            <button
              type="button"
              title="Reject task"
              data-task-reject-button
              onClick={() => void rejectTask(task.taskId, "Rejected from task card")}
              className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[rgba(217,85,85,0.28)] text-[var(--status-red)] hover:bg-[rgba(217,85,85,0.08)]"
            >
              <X size={12} />
            </button>
          </>
        )}
        {isTerminalTaskStatus(task.status) && (
          <button
            type="button"
            title="Archive task"
            data-task-archive-button
            onClick={() => void removeTask(task.taskId)}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[rgba(201,168,76,0.28)] text-[var(--accent-gold)] hover:bg-[rgba(201,168,76,0.08)]"
          >
            <Check size={12} />
          </button>
        )}
      </div>
    </div>
    {open && <TaskActivityModal task={task} onClose={() => setOpen(false)} />}
    </>
  );
}

function TaskActivityModal({ task, onClose }: { task: TaskBoardTask; onClose: () => void }) {
  const meta = taskStatusMeta[task.status];
  const loadObservations = useTaskBoardStore((state) => state.loadObservations);
  const [observations, setObservations] = useState<unknown[]>([]);
  const normalizedObservations = normalizeTaskObservations(observations);

  useEffect(() => {
    let cancelled = false;
    void loadObservations(task.taskId).then((nextObservations) => {
      if (!cancelled) setObservations(nextObservations);
    });
    return () => {
      cancelled = true;
    };
  }, [loadObservations, task.taskId]);

  return (
    <div data-task-activity-modal className="absolute inset-0 z-[90] flex items-center justify-center bg-[rgba(3,8,14,0.58)] px-4">
      <div className="w-[min(520px,92vw)] rounded-[12px] border border-[var(--glass-border-hi)] bg-[rgba(13,27,46,0.96)] p-4 shadow-[0_22px_60px_rgba(0,0,0,0.48)]">
        <div className="mb-3 flex items-center gap-2">
          <StatusDot tone={meta.tone} size={6} />
          <span className="mono text-[10px] font-semibold uppercase tracking-[1.4px] text-[var(--text-secondary)]">{meta.label}</span>
          <button title="Close" onClick={onClose} className="ml-auto text-[var(--text-secondary)] hover:text-[var(--accent-cyan)]">
            <X size={16} />
          </button>
        </div>
        <h3 className="m-0 text-[15px] font-extrabold text-[var(--text-primary)]">{task.description}</h3>
        <div className="mono mt-3 grid grid-cols-[120px_1fr] gap-y-2 text-[10px] text-[var(--text-secondary)]">
          <span>task</span><span className="truncate text-[var(--text-primary)]">{task.taskId}</span>
          <span>source</span><span>{task.source}</span>
          <span>created</span><span>{new Date(task.created).toLocaleString()}</span>
          <span>agent</span><span>{task.assignedAgent ?? "unbound"}</span>
        </div>
        {normalizedObservations.length > 0 && (
          <div
            data-observation-list
            data-no-raw-jsonl="true"
            className="mt-4 flex max-h-[220px] flex-col gap-2 overflow-auto rounded-[8px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.42)] p-3"
          >
            <div className="mono text-[9px] uppercase tracking-[1.2px] text-[var(--text-muted)]">Observations</div>
            {normalizedObservations.map((entry) => {
              if (entry.kind === "reasoning-group") {
                return (
                  <div key={entry.key} data-observation-kind="reasoning-group" className="rounded-[7px] border border-[var(--glass-border)] bg-[rgba(13,27,46,0.48)] p-2">
                    <div className="mono mb-1 text-[9px] font-semibold uppercase tracking-[1.1px] text-[var(--accent-cyan)]">Reasoning · {entry.count} steps</div>
                    <p className="m-0 text-[11px] font-semibold leading-[1.45] text-[var(--text-secondary)]">{entry.content}</p>
                  </div>
                );
              }
              if (entry.kind === "tool-pair") {
                const command = stringValue(entry.command.command) || stringValue(asRecord(entry.tool.input).command);
                const output = asRecord(entry.tool.output);
                return (
                  <div key={entry.key} data-observation-kind="tool-pair" className="rounded-[7px] border border-[rgba(58,123,213,0.28)] bg-[rgba(58,123,213,0.08)] p-2">
                    <div className="mono mb-1 text-[9px] font-semibold uppercase tracking-[1.1px] text-[var(--accent-blue)]">Command + Tool</div>
                    <div className="mono text-[10px] text-[var(--text-secondary)]">{command}</div>
                    <div className="mono mt-1 text-[9.5px] text-[var(--text-muted)]">
                      status {String(entry.command.status ?? (entry.tool.ok === false ? "failed" : "succeeded"))}
                      {output.exitCode !== undefined ? ` · exit ${String(output.exitCode)}` : ""}
                    </div>
                    {output.stdout !== undefined && (
                      <div className="mt-1 text-[10px] font-semibold text-[var(--text-secondary)]">{compactObservationText(output.stdout, 180)}</div>
                    )}
                  </div>
                );
              }
              return (
                <div key={entry.key} data-observation-kind="event-card" className="rounded-[7px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.36)] p-2">
                  <div className="mono mb-1 text-[9px] font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">
                    {stringValue(entry.event.type) || "Event"}
                  </div>
                  <div className="text-[10px] font-semibold leading-[1.45] text-[var(--text-secondary)]">{compactObservationText(entry.event, 220)}</div>
                </div>
              );
            })}
          </div>
        )}
        <div className="mt-4 rounded-[8px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.42)] p-3">
          <div className="mono mb-2 text-[9px] uppercase tracking-[1.2px] text-[var(--text-muted)]">State history</div>
          {task.stateHistory.length === 0 ? (
            <div className="text-[11px] font-semibold text-[var(--text-secondary)]">No transitions recorded.</div>
          ) : (
            <div className="flex max-h-[160px] flex-col gap-1.5 overflow-auto">
              {task.stateHistory.map((entry) => (
                <div key={`${entry.at}-${entry.to}`} className="mono text-[10px] text-[var(--text-secondary)]">
                  {entry.from} → <span className="text-[var(--text-primary)]">{entry.to}</span>
                </div>
              ))}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

function TaskDetailsPanel({
  mode,
  rightOffset,
}: {
  mode: "docked" | "detached";
  rightOffset?: number;
}) {
  return (
    <PanelChrome panelId="taskDetails" mode={mode} rightOffset={rightOffset}>
      <div className="flex-1 overflow-auto px-5 py-5">
        <div className="mb-4 flex items-center gap-2">
          <StatusDot tone="blue" pulse size={6} />
          <span className="mono text-[10px] font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">T-02b</span>
          <Badge tone="gold">DETAILS</Badge>
        </div>
        <h2 className="m-0 text-[18px] font-extrabold leading-[1.2] text-[var(--text-primary)]">
          Detachable panel system
        </h2>
        <p className="m-0 mt-3 text-[12.5px] font-semibold leading-[1.6] text-[var(--text-secondary)]">
          Port the panel lifecycle to Tauri windows while keeping panel intent in the renderer: dock first, pop out from
          an already docked panel, persist bounds, then return cleanly to the main surface.
        </p>
        <div className="mt-5 flex flex-col gap-2">
          {[
            "Header buttons dock first",
            "Popout creates always-on-top WebviewWindow",
            "Bounds persist under the override data root",
            "Task board uses an anchored column",
          ].map((item) => (
            <div key={item} className="flex items-center gap-2 rounded-[9px] border border-[var(--glass-border)] bg-[rgba(13,27,46,0.44)] px-3 py-2.5">
              <StatusDot tone="green" size={5} />
              <span className="text-[12px] font-semibold text-[var(--text-primary)]">{item}</span>
            </div>
          ))}
        </div>
        <div className="mono mt-5 rounded-[10px] border border-[rgba(201,168,76,0.18)] bg-[rgba(201,168,76,0.05)] p-3 text-[10.5px] leading-[1.6] text-[var(--accent-gold)]">
          Position store: config/panel-state.json under the active data root
        </div>
      </div>
    </PanelChrome>
  );
}

function ActiveCavemanSession() {
  const messages = useChatStore((state) => state.messages);
  const bottomRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    bottomRef.current?.scrollIntoView({ block: "end", behavior: "smooth" });
  }, [messages]);

  return (
    <section
      data-chat-timeline
      className="absolute bottom-[178px] left-[60px] right-0 top-14 z-10 flex justify-center overflow-hidden px-8 pt-6"
    >
      <div className="flex w-full max-w-[760px] flex-col gap-5 overflow-y-auto pb-8 pr-2">
        {messages.length === 0 ? (
          <div className="mt-auto rounded-[14px] border border-[rgba(77,184,200,0.22)] bg-[rgba(20,34,54,0.34)] px-4 py-3 text-[13px] font-semibold leading-[1.55] text-[var(--text-secondary)]">
            CAVEMAN is listening.
          </div>
        ) : (
          messages.map((message) => <ChatTimelineBubble key={message.id} message={message} />)
        )}
        <div ref={bottomRef} />
      </div>
    </section>
  );
}

function ChatTimelineBubble({ message }: { message: ChatTimelineMessage }) {
  const isUser = message.role === "user";
  const copyMessage = useChatStore((state) => state.copyMessage);
  const editUserMessage = useChatStore((state) => state.editUserMessage);
  const regenerateAssistantMessage = useChatStore((state) => state.regenerateAssistantMessage);
  const isStreaming = useChatStore((state) => state.isStreaming);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(message.content);
  const [actionError, setActionError] = useState<string | null>(null);
  const statusText =
    message.status === "streaming"
      ? "streaming"
      : message.status === "stopped"
        ? "stopped"
        : message.noModel
          ? "model required"
          : message.status === "error"
            ? "error"
            : "";

  useEffect(() => {
    if (!editing) setDraft(message.content);
  }, [editing, message.content]);

  if (message.status === "notice") {
    return (
      <article
        data-chat-message-role={message.role}
        data-chat-message-status={message.status}
        data-chat-message-no-model={message.noModel ?? false}
        data-chat-system-notice="true"
        className="flex justify-center"
      >
        <div className="mono max-w-[640px] rounded-[8px] border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.08)] px-3 py-2 text-center text-[10.5px] font-semibold uppercase tracking-[1px] text-[var(--accent-gold)]">
          {message.content}
        </div>
      </article>
    );
  }

  const handleCopy = async () => {
    setActionError(null);
    const copied = await copyMessage(message.id);
    if (!copied) setActionError("Nothing to copy.");
  };

  const handleEditConfirm = async () => {
    const nextContent = draft.trim();
    if (!nextContent) {
      setActionError("Message cannot be empty.");
      return;
    }
    setActionError(null);
    setEditing(false);
    const result = await editUserMessage(message.id, nextContent);
    if (result.kind === "error") setActionError("Edit rerun failed.");
  };

  const handleRegenerate = async () => {
    setActionError(null);
    const result = await regenerateAssistantMessage(message.id);
    if (result.kind === "error") setActionError("Regenerate failed.");
  };

  return (
    <article
      data-chat-message-role={message.role}
      data-chat-message-status={message.status}
      data-chat-message-no-model={message.noModel ?? false}
      className={cn("flex flex-col", isUser ? "items-end" : "items-start")}
    >
      {!isUser && (
        <div className="mb-2 flex items-center gap-2">
          <div className="flex h-4 w-4 items-center justify-center rounded-full border border-[rgba(77,184,200,0.25)] bg-[rgba(77,184,200,0.08)]">
            <StatusDot tone={message.noModel ? "amber" : "cyan"} size={5} />
          </div>
          <span className="mono text-[9.5px] font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">CAVEMAN</span>
          {statusText && <span className="mono text-[9px] font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">{statusText}</span>}
          <div className="ml-1 flex items-center gap-1">
            <button
              type="button"
              title="Copy"
              data-chat-copy-button
              disabled={message.status === "streaming"}
              onClick={() => void handleCopy()}
              className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.48)] text-[var(--text-secondary)] transition hover:border-[rgba(77,184,200,0.34)] hover:text-[var(--accent-cyan)] disabled:cursor-not-allowed disabled:opacity-45"
            >
              <Copy size={12} />
            </button>
            <button
              type="button"
              title="Regenerate"
              data-chat-regenerate-button
              disabled={isStreaming || message.noModel}
              onClick={() => void handleRegenerate()}
              className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.48)] text-[var(--text-secondary)] transition hover:border-[rgba(77,184,200,0.34)] hover:text-[var(--accent-cyan)] disabled:cursor-not-allowed disabled:opacity-45"
            >
              <RefreshCw size={12} />
            </button>
          </div>
        </div>
      )}
      {isUser && (
        <div className="mb-1 flex items-center justify-end gap-1">
          <button
            type="button"
            title="Edit"
            data-chat-edit-button
            disabled={isStreaming}
            onClick={() => {
              setDraft(message.content);
              setEditing(true);
            }}
            className="flex h-6 w-6 items-center justify-center rounded-[6px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.48)] text-[var(--text-secondary)] transition hover:border-[rgba(77,184,200,0.34)] hover:text-[var(--accent-cyan)] disabled:cursor-not-allowed disabled:opacity-45"
          >
            <Pencil size={12} />
          </button>
        </div>
      )}
      <div
        className={cn(
          "max-w-[min(720px,92%)] rounded-[14px] px-4 py-3 text-[13.5px] font-semibold leading-[1.6] shadow-[0_10px_28px_rgba(0,0,0,0.14)]",
          isUser
            ? "bg-[rgba(20,34,54,0.62)] text-[var(--text-primary)]"
            : message.noModel
              ? "border border-[rgba(217,144,58,0.35)] bg-[rgba(217,144,58,0.08)] text-[var(--text-primary)]"
              : "bg-transparent px-0 text-[var(--text-primary)] shadow-none",
        )}
      >
        {message.reasoningContent && !message.content && (
          <div className="mb-2 rounded-[10px] border border-[rgba(77,184,200,0.18)] bg-[rgba(77,184,200,0.06)] px-3 py-2 text-[12px] text-[var(--text-secondary)]">
            {message.reasoningContent}
          </div>
        )}
        {editing && isUser ? (
          <div className="flex min-w-[min(560px,74vw)] flex-col gap-2">
            <textarea
              data-chat-edit-input
              value={draft}
              rows={4}
              onChange={(event) => setDraft(event.currentTarget.value)}
              className="min-h-[104px] w-full resize-none rounded-[10px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.58)] px-3 py-2 text-[13px] font-semibold leading-[1.5] text-[var(--text-primary)] outline-none focus:border-[rgba(77,184,200,0.42)]"
            />
            <div className="flex justify-end gap-1.5">
              <button
                type="button"
                title="Cancel"
                data-chat-edit-cancel
                onClick={() => {
                  setDraft(message.content);
                  setEditing(false);
                }}
                className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[var(--glass-border)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
              >
                <X size={13} />
              </button>
              <button
                type="button"
                title="Save"
                data-chat-edit-confirm
                disabled={isStreaming}
                onClick={() => void handleEditConfirm()}
                className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[rgba(77,184,200,0.35)] bg-[rgba(77,184,200,0.12)] text-[var(--accent-cyan)] disabled:cursor-not-allowed disabled:opacity-45"
              >
                <Check size={13} />
              </button>
            </div>
          </div>
        ) : isUser || message.noModel ? (
          <span className="whitespace-pre-wrap">{message.content}</span>
        ) : (
          <ChatMarkdown content={message.content || message.reasoningContent || ""} />
        )}
        {isUser && message.attachments && message.attachments.length > 0 && (
          <SmartPasteTimelineCards attachments={message.attachments} />
        )}
        {message.status === "streaming" && <span className="ml-1 animate-[blink_1s_infinite] border-r-2 border-[var(--accent-cyan)] pr-px"> </span>}
        {!isUser && message.previousResponse && (
          <details data-chat-previous-response className="mt-3 rounded-[8px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.28)] px-3 py-2 text-[12px] text-[var(--text-secondary)]">
            <summary className="mono cursor-pointer text-[10px] font-semibold uppercase tracking-[1px] text-[var(--text-muted)]">
              previous response
            </summary>
            <div className="mt-2 max-h-[160px] overflow-auto whitespace-pre-wrap">{message.previousResponse}</div>
          </details>
        )}
        {actionError && <div className="mt-2 text-[11px] font-semibold text-[var(--status-red)]">{actionError}</div>}
      </div>
    </article>
  );
}

function SmartPasteTimelineCards({ attachments }: { attachments: SmartPasteAttachment[] }) {
  return (
    <div data-smart-paste-timeline-card-list className="mt-3 flex flex-col gap-2">
      {attachments.map((attachment) => (
        <SmartPasteTimelineCard key={attachment.id} attachment={attachment} />
      ))}
    </div>
  );
}

function SmartPasteTimelineCard({ attachment }: { attachment: SmartPasteAttachment }) {
  const [expanded, setExpanded] = useState(false);
  return (
    <div
      data-smart-paste-timeline-card
      data-smart-paste-filename={attachment.filename}
      data-smart-paste-mode={attachment.mode}
      data-smart-paste-rag={attachment.rag?.status === "ready"}
      data-smart-paste-retrieved-chunk-count={attachment.retrievedChunkCount ?? 0}
      data-expanded={expanded}
      className="min-w-[min(560px,74vw)] overflow-hidden rounded-[10px] border border-[rgba(77,184,200,0.24)] bg-[rgba(8,14,24,0.32)]"
    >
      <button
        type="button"
        data-smart-paste-card-toggle
        onClick={() => setExpanded((value) => !value)}
        className="flex w-full items-center gap-2 px-3 py-2 text-left"
      >
        <FileText size={13} className="shrink-0 text-[var(--accent-cyan)]" />
        <span className="min-w-0 flex-1 truncate text-[12px] font-semibold text-[var(--text-primary)]">
          {attachment.filename}
        </span>
        <span className="mono shrink-0 text-[9.5px] font-semibold text-[var(--text-secondary)]">
          {attachment.characterCount.toLocaleString()} chars
        </span>
        {attachment.retrievedChunkCount ? (
          <span
            data-smart-paste-rag-chunk-count
            className="mono shrink-0 rounded-[5px] border border-[rgba(201,168,76,0.3)] bg-[rgba(201,168,76,0.08)] px-1.5 py-0.5 text-[9px] font-semibold text-[var(--accent-gold)]"
          >
            {attachment.retrievedChunkCount} chunks retrieved
          </span>
        ) : null}
      </button>
      {expanded && (
        <div
          data-smart-paste-card-body
          className="max-h-[260px] overflow-auto border-t border-[var(--glass-border)] bg-[rgba(8,14,24,0.46)] px-3 py-3"
        >
          {attachment.summary && (
            <div className="mb-3 rounded-[8px] border border-[rgba(201,168,76,0.2)] bg-[rgba(201,168,76,0.06)] px-3 py-2 text-[12px] leading-[1.55] text-[var(--accent-gold)]">
              {attachment.summary}
            </div>
          )}
          <pre className="m-0 whitespace-pre-wrap break-words font-sans text-[12px] font-semibold leading-[1.6] text-[var(--text-secondary)]">
            {attachment.text}
          </pre>
        </div>
      )}
    </div>
  );
}

const chatMarkdownComponents: Components = {
  code({ className, children, ...props }) {
    const language = /language-(\w+)/.exec(className ?? "")?.[1];
    const code = String(children).replace(/\n$/, "");
    if (language) {
      return (
        <SyntaxHighlighter
          language={language}
          PreTag="div"
          style={oneDark}
          customStyle={{
            margin: "12px 0",
            borderRadius: 10,
            border: "1px solid var(--glass-border)",
            background: "rgba(8,14,24,0.72)",
            fontSize: "12px",
            lineHeight: 1.55,
          }}
        >
          {code}
        </SyntaxHighlighter>
      );
    }
    return (
      <code className="mono rounded-[5px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.54)] px-1.5 py-0.5 text-[12px] text-[var(--accent-gold)]" {...props}>
        {children}
      </code>
    );
  },
  p({ children }) {
    return <p className="m-0 mb-3 last:mb-0">{children}</p>;
  },
  ul({ children }) {
    return <ul className="my-3 list-disc pl-5">{children}</ul>;
  },
  ol({ children }) {
    return <ol className="my-3 list-decimal pl-5">{children}</ol>;
  },
  a({ children, href }) {
    return (
      <a href={href} className="text-[var(--accent-cyan)] underline decoration-[rgba(77,184,200,0.35)] underline-offset-4">
        {children}
      </a>
    );
  },
};

function ChatMarkdown({ content }: { content: string }) {
  return (
    <div className="min-w-0 text-[13.5px] font-semibold leading-[1.65] text-[var(--text-primary)]">
      <ReactMarkdown remarkPlugins={[remarkGfm]} components={chatMarkdownComponents}>
        {content || " "}
      </ReactMarkdown>
    </div>
  );
}

function NewSessionEmptyState() {
  const refreshToken = useChatStore((state) => state.sessionListRefreshToken);
  const listSessions = useChatStore((state) => state.listSessions);
  const loadSessionById = useChatStore((state) => state.loadSessionById);
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);

  useEffect(() => {
    let cancelled = false;
    void listSessions().then((nextSessions) => {
      if (!cancelled) setSessions(nextSessions);
    });
    return () => {
      cancelled = true;
    };
  }, [listSessions, refreshToken]);

  const recentSessions = sessions.slice(0, 3);

  return (
    <section className="absolute inset-y-0 left-[60px] right-0 z-10 flex items-center justify-center px-8 pb-[220px] pt-10 max-[700px]:px-4 max-[700px]:pb-[190px]">
      <div className="flex w-full max-w-[760px] flex-col items-center">
        <img
          src="/code-dweller-logo.png"
          alt=""
          className="h-[260px] w-[260px] translate-y-[-58px] object-contain brightness-110 drop-shadow-[0_0_34px_rgba(77,184,200,0.28)] max-[700px]:h-[190px] max-[700px]:w-[190px] max-[700px]:translate-y-[-38px]"
        />
        <h1 className="m-0 mt-[-10px] text-center text-[44px] font-extrabold leading-none tracking-normal text-[var(--text-primary)] max-[700px]:text-[34px]">
          Code Dweller
        </h1>
        <p className="mono m-0 mt-3 text-center text-[14px] tracking-[1.3px] text-[var(--text-secondary)] max-[700px]:text-[11px] max-[700px]:tracking-[0.6px]">
          Build shit. Break shit. Build it again.
        </p>
        <div className="mono mt-7 text-center text-[10px] font-semibold uppercase tracking-[3px] text-[var(--text-secondary)] max-[700px]:tracking-[1.4px]">
          -- continue where you left off --
        </div>
        <div className="mt-4 grid w-full grid-cols-[repeat(3,minmax(0,1fr))_120px] gap-2.5 max-[860px]:grid-cols-2 max-[560px]:grid-cols-1">
          {recentSessions.map((session) => (
            <RecentSessionChip
              key={session.sessionId}
              session={session}
              onLoad={() => void loadSessionById(session.sessionId)}
            />
          ))}
          <button className="mono flex min-h-[64px] items-center justify-center rounded-[10px] border border-dashed border-[var(--glass-border-hi)] bg-[rgba(13,27,46,0.2)] px-4 text-[11px] tracking-[0.8px] text-[var(--text-secondary)] transition hover:border-[var(--accent-cyan)] hover:bg-[rgba(77,184,200,0.06)] hover:text-[var(--accent-cyan)]">
            <History size={12} className="mr-2" />
            all {sessions.length} -&gt;
          </button>
        </div>
      </div>
    </section>
  );
}

function RecentSessionChip({ session, onLoad }: { session: SessionMetadata; onLoad: () => void }) {
  return (
    <button
      onClick={onLoad}
      data-session-row
      data-session-id={session.sessionId}
      data-session-updated-at={session.updatedAt}
      className="group min-h-[64px] rounded-[10px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.52)] px-3.5 py-3 text-left shadow-[0_12px_24px_rgba(0,0,0,0.16)] transition hover:border-[rgba(77,184,200,0.32)] hover:bg-[rgba(20,34,54,0.68)]"
    >
      <StatusDot tone="cyan" size={5} />
      <div className="mt-2 truncate text-[13px] font-semibold text-[var(--text-primary)]">{session.title}</div>
      <div className="mono mt-1 truncate text-[10px] tracking-[0.6px] text-[var(--text-secondary)]">
        {formatSessionTimestamp(session.updatedAt)} · {session.messageCount} msgs
      </div>
    </button>
  );
}

function SlashCommandPopup({
  commands,
  selectedIndex,
  onSelect,
}: {
  commands: SlashCommandDefinition[];
  selectedIndex: number;
  onSelect: (command: SlashCommandDefinition) => void;
}) {
  return (
    <div
      data-slash-command-popup
      className="mb-[-2px] w-full max-w-[760px] rounded-[12px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.92)] p-1.5 shadow-[0_16px_38px_rgba(0,0,0,0.42)] backdrop-blur-[28px]"
      role="listbox"
      aria-label="Slash commands"
    >
      {commands.map((command, index) => (
        <button
          key={command.displayName ?? command.name}
          type="button"
          data-slash-command-option={command.name}
          data-selected={index === selectedIndex}
          role="option"
          aria-selected={index === selectedIndex}
          onMouseDown={(event) => {
            event.preventDefault();
            onSelect(command);
          }}
          className={cn(
            "flex w-full items-center gap-3 rounded-[8px] px-3 py-2 text-left transition",
            index === selectedIndex ? "bg-[rgba(77,184,200,0.13)]" : "hover:bg-[rgba(77,184,200,0.07)]",
          )}
        >
          <span className="mono w-[150px] shrink-0 text-[12px] font-semibold text-[var(--accent-cyan)]">
            /{command.displayName ?? command.name}
          </span>
          <span className="min-w-0 truncate text-[12px] font-semibold text-[var(--text-secondary)]">
            {command.description}
          </span>
        </button>
      ))}
    </div>
  );
}

function ChatBubble({
  variant = "active",
  contextOpen = false,
  onContextToggle,
  onModeChange,
  onOpenModelCenter,
}: {
  variant?: "agentic" | "active" | "empty" | "code";
  contextOpen?: boolean;
  onContextToggle?: () => void;
  onModeChange?: (mode: ChatMode) => void;
  onOpenModelCenter?: () => void;
}) {
  const isEmpty = variant === "empty";
  const isAgentic = variant === "agentic";
  const isCaveman = variant === "agentic" || variant === "active" || variant === "empty";
  const [isComposerFocused, setIsComposerFocused] = useState(false);
  const [draft, setDraft] = useState("");
  const [sendError, setSendError] = useState<string | null>(null);
  const composerRef = useRef<HTMLTextAreaElement | null>(null);
  const isStreaming = useChatStore((state) => state.isStreaming);
  const sendMessage = useChatStore((state) => state.sendMessage);
  const stopActive = useChatStore((state) => state.stopActive);
  const createNewSession = useChatStore((state) => state.createNewSession);
  const insertAssistantNotice = useChatStore((state) => state.insertAssistantNotice);
  const runCompact = useChatStore((state) => state.runCompact);
  const smartPasteAttachments = useChatStore((state) => state.smartPasteAttachments);
  const dismissSmartPasteAttachment = useChatStore((state) => state.dismissSmartPasteAttachment);
  const incognito = useChatStore((state) => state.incognito);
  const toggleIncognito = useChatStore((state) => state.toggleIncognito);
  const receiveSmartPaste = useChatStore((state) => state.receiveSmartPaste);
  const noThink = usePanelStore((state) => state.noThink);
  const toggleNoThink = usePanelStore((state) => state.toggleNoThink);
  const focusGlow = isAgentic
    ? "border-[rgba(58,123,213,0.56)] shadow-[0_12px_48px_rgba(0,0,0,0.5),0_0_0_1px_rgba(58,123,213,0.18),0_0_28px_rgba(58,123,213,0.16)]"
      : isCaveman
      ? "border-[rgba(77,184,200,0.52)] shadow-[0_12px_48px_rgba(0,0,0,0.5),0_0_0_1px_rgba(77,184,200,0.16),0_0_28px_rgba(77,184,200,0.16)]"
      : "border-[rgba(201,168,76,0.5)] shadow-[0_12px_48px_rgba(0,0,0,0.5),0_0_0_1px_rgba(201,168,76,0.15),0_0_28px_rgba(201,168,76,0.14)]";
  const canSend = draft.trim().length > 0 || smartPasteAttachments.length > 0;
  const slashPrefix = draft.startsWith("/") && !draft.includes("\n") ? draft.slice(1).split(/\s+/)[0] : "";
  const slashMatches = draft.startsWith("/") && !draft.includes("\n") ? filterSlashCommands(slashPrefix) : [];
  const [slashSelectedIndex, setSlashSelectedIndex] = useState(0);

  useEffect(() => {
    setSlashSelectedIndex(0);
  }, [slashPrefix]);

  const slashContext = {
    startNewSession: async () => {
      await createNewSession();
    },
    openModelCenter: () => onOpenModelCenter?.(),
    interrupt: stopActive,
    insertAssistantMessage: insertAssistantNotice,
    runCompact,
  };

  const dispatchDraftSlashCommand = async (input: string) => {
    const result = await dispatchSlashCommand(input, slashContext);
    if (!result.handled) return false;
    if (!result.keepInput) setDraft("");
    return true;
  };

  const handleSubmit = async (event?: FormEvent) => {
    event?.preventDefault();
    setSendError(null);
    if (isStreaming) {
      await stopActive();
      return;
    }
    const nextMessage = draft.trim();
    if (!nextMessage && smartPasteAttachments.length === 0) return;
    if (smartPasteAttachments.length === 0 && nextMessage.startsWith("/") && (await dispatchDraftSlashCommand(nextMessage))) return;
    setDraft("");
    try {
      await sendMessage(nextMessage);
    } catch (error) {
      setDraft(nextMessage);
      setSendError(error instanceof Error ? error.message : String(error));
    }
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (slashMatches.length > 0) {
      if (event.key === "ArrowDown") {
        event.preventDefault();
        setSlashSelectedIndex((index) => (index + 1) % slashMatches.length);
        return;
      }
      if (event.key === "ArrowUp") {
        event.preventDefault();
        setSlashSelectedIndex((index) => (index - 1 + slashMatches.length) % slashMatches.length);
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        setDraft("");
        return;
      }
      if (event.key === "Enter" && !event.shiftKey) {
        event.preventDefault();
        const command = slashMatches[slashSelectedIndex] ?? slashMatches[0];
        if (command.fillInput) {
          setDraft(command.fillInput);
          return;
        }
        void dispatchDraftSlashCommand(`/${command.name}`);
        return;
      }
    }
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      void handleSubmit();
    }
  };

  const insertDraftText = (text: string) => {
    const target = composerRef.current;
    const current = target?.value ?? draft;
    const start = target?.selectionStart ?? current.length;
    const end = target?.selectionEnd ?? start;
    const nextDraft = `${current.slice(0, start)}${text}${current.slice(end)}`;
    setDraft(nextDraft);
    window.requestAnimationFrame(() => {
      target?.focus();
      const cursor = start + text.length;
      target?.setSelectionRange(cursor, cursor);
    });
  };

  const handlePaste = (event: ClipboardEvent<HTMLTextAreaElement>) => {
    const text = event.clipboardData.getData("text/plain");
    if (receiveSmartPaste(text, "native")) event.preventDefault();
  };

  const handleContextMenu = (event: MouseEvent<HTMLTextAreaElement>) => {
    if (!navigator.clipboard?.readText) return;
    event.preventDefault();
    void navigator.clipboard
      .readText()
      .then((text) => {
        if (!text) return;
        if (!receiveSmartPaste(text, "context-menu")) insertDraftText(text);
      })
      .catch(() => undefined);
  };

  return (
    <div
      className={cn(
        "absolute bottom-6 z-30 flex flex-col items-center gap-2.5",
        isAgentic
          ? "left-[300px] right-[520px] max-[1100px]:left-[76px] max-[1100px]:right-[330px]"
          : isCaveman
            ? "left-[calc(60px+min(18vw,360px))] right-[min(18vw,360px)] max-[759px]:left-[76px] max-[759px]:right-4"
            : "left-[380px] right-[540px]",
      )}
    >
      {contextOpen && <ContextDetailsPopover />}
      <SmartPasteModal onInsert={insertDraftText} />
      {slashMatches.length > 0 && (
        <SlashCommandPopup
          commands={slashMatches}
          selectedIndex={slashSelectedIndex}
          onSelect={(command) => {
            if (command.fillInput) {
              setDraft(command.fillInput);
              return;
            }
            void dispatchDraftSlashCommand(`/${command.name}`);
          }}
        />
      )}
      <form
        onSubmit={(event) => void handleSubmit(event)}
        onBlur={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget)) setIsComposerFocused(false);
        }}
        onFocus={() => setIsComposerFocused(true)}
        onMouseDown={() => setIsComposerFocused(true)}
        className={cn(
          "w-full max-w-[760px] rounded-[22px] border bg-[rgba(13,27,46,0.68)] px-3.5 pb-3 pt-3.5 backdrop-blur-[40px] outline-none transition-[border-color,box-shadow] duration-200",
          isComposerFocused ? focusGlow : "border-[var(--glass-border-hi)] shadow-[0_12px_48px_rgba(0,0,0,0.5)]",
        )}
      >
        {smartPasteAttachments.length > 0 && (
          <ComposerSmartPasteCards
            attachments={smartPasteAttachments}
            onDismiss={dismissSmartPasteAttachment}
          />
        )}
        <textarea
          ref={composerRef}
          data-chat-composer
          value={draft}
          rows={2}
          onChange={(event) => setDraft(event.currentTarget.value)}
          onKeyDown={handleKeyDown}
          onPaste={handlePaste}
          onContextMenu={handleContextMenu}
          placeholder={isEmpty ? "what are we breaking today" : "message CAVEMAN"}
          className="mb-3 block max-h-[150px] min-h-[46px] w-full resize-none border-0 bg-transparent text-[14.5px] font-semibold leading-[1.45] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-secondary)]"
        />
        {sendError && <div className="mb-2 text-[12px] font-semibold text-[var(--status-red)]">{sendError}</div>}
        <TokenCounter />
        <div className="flex min-w-0 flex-nowrap items-center gap-1 overflow-visible">
          <BubbleIcon icon={Plus} title="Attach" />
          <ComposerToggle icon={Brain} title="No-think" active={noThink} onClick={toggleNoThink} dataKey="no-think" />
          <ComposerToggle icon={Ghost} title="Incognito" active={incognito} onClick={toggleIncognito} dataKey="incognito" />
          <div className="mx-px h-[18px] w-px shrink-0 bg-[var(--glass-border)]" />
          <Chip icon={Cpu} text="gpt-oss-120b" tone="cyan" suffix="HIGH" maxLabelWidth={104} />
          <PermissionsChip />
          {variant === "code" && <Chip icon={Folder} text="code_dweller_dev" tone="gold" maxLabelWidth={112} />}
          <div className="flex-1" />
          <ModePicker mode={isAgentic ? "agentic" : isCaveman ? "caveman" : "code"} onModeChange={onModeChange} />
          <ContextRing active={contextOpen} onClick={onContextToggle} />
          <BubbleIcon icon={Mic} title="Voice" />
          <button
            type="submit"
            data-chat-send-button={!isStreaming}
            data-chat-stop-button={isStreaming}
            disabled={!isStreaming && !canSend}
            title={isStreaming ? "Stop" : "Send"}
            className={cn(
              "flex h-8 w-8 items-center justify-center rounded-full border-0 text-[var(--bg-base)]",
              !isStreaming && !canSend && "cursor-not-allowed opacity-45",
              isAgentic
                ? "bg-[var(--accent-blue)] shadow-[0_0_18px_rgba(58,123,213,0.45)] text-[var(--text-primary)]"
                : isCaveman
                ? "bg-[var(--accent-cyan)] shadow-[0_0_18px_rgba(77,184,200,0.45)]"
                : "bg-[var(--accent-gold)] shadow-[0_0_16px_rgba(201,168,76,0.33)]",
            )}
          >
            {isStreaming ? <X size={14} strokeWidth={2.2} /> : <ArrowUp size={14} strokeWidth={2.2} />}
          </button>
        </div>
      </form>
    </div>
  );
}

function ContextDetailsPopover() {
  return (
    <div className="mb-[-2px] w-[280px] rounded-[14px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.84)] px-4 py-3 shadow-[0_18px_42px_rgba(0,0,0,0.42),0_0_0_1px_rgba(77,184,200,0.04)] backdrop-blur-[30px]">
      <div className="mono flex items-center justify-between text-[10px] font-semibold uppercase tracking-[0.9px] text-[var(--text-secondary)]">
        <span>Context</span>
        <span className="text-[var(--text-primary)]">Live</span>
      </div>
      <div className="mt-2">
        <TokenCounter surface="popover" />
      </div>
      <div className="mt-4 flex items-center justify-between border-t border-[var(--glass-border)] pt-3">
        <span className="mono flex items-center gap-1.5 text-[9.5px] font-semibold text-[var(--text-secondary)]">
          <Cpu size={10} className="text-[var(--text-muted)]" />
          gpt-oss-120b · HIGH
        </span>
        <button className="mono text-[9.5px] font-semibold text-[var(--text-secondary)] hover:text-[var(--accent-cyan)]">
          /compact -&gt;
        </button>
      </div>
    </div>
  );
}

function ComposerSmartPasteCards({
  attachments,
  onDismiss,
}: {
  attachments: SmartPasteAttachment[];
  onDismiss: (attachmentId: string) => boolean;
}) {
  return (
    <div data-smart-paste-input-card-list className="mb-2 flex flex-wrap gap-2">
      {attachments.map((attachment) => (
        <div
          key={attachment.id}
          data-smart-paste-input-card
          data-smart-paste-filename={attachment.filename}
          data-smart-paste-character-count={attachment.characterCount}
          data-smart-paste-mode={attachment.mode}
          data-smart-paste-rag={attachment.rag?.status === "ready"}
          data-smart-paste-rag-chunks={attachment.rag?.chunkCount ?? 0}
          className="flex min-w-0 max-w-full items-center gap-2 rounded-[8px] border border-[rgba(77,184,200,0.28)] bg-[rgba(77,184,200,0.08)] px-2.5 py-1.5"
        >
          <FileText size={13} className="shrink-0 text-[var(--accent-cyan)]" />
          <span className="min-w-0 truncate text-[11.5px] font-semibold text-[var(--text-primary)]">
            {attachment.filename}
          </span>
          <span className="mono shrink-0 text-[9.5px] font-semibold text-[var(--text-secondary)]">
            {attachment.characterCount.toLocaleString()}
          </span>
          {attachment.rag?.status === "ready" && (
            <span className="mono shrink-0 rounded-[5px] border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.08)] px-1.5 py-0.5 text-[8.5px] font-semibold text-[var(--accent-gold)]">
              {attachment.rag.chunkCount} chunks
            </span>
          )}
          <button
            type="button"
            title="Remove attached context"
            data-smart-paste-dismiss-card={attachment.id}
            onClick={() => onDismiss(attachment.id)}
            className="flex h-5 w-5 shrink-0 items-center justify-center rounded-[5px] text-[var(--text-secondary)] transition hover:bg-[rgba(255,255,255,0.08)] hover:text-[var(--status-red)]"
          >
            <X size={11} />
          </button>
        </div>
      ))}
    </div>
  );
}

function SmartPasteModal({ onInsert }: { onInsert: (text: string) => void }) {
  const modal = useChatStore((state) => state.smartPasteModal);
  const closeSmartPaste = useChatStore((state) => state.closeSmartPaste);
  const acceptSmartPaste = useChatStore((state) => state.acceptSmartPaste);
  const attachSmartPasteAsContext = useChatStore((state) => state.attachSmartPasteAsContext);
  const summarizeSmartPaste = useChatStore((state) => state.summarizeSmartPaste);
  const smartPasteError = useChatStore((state) => state.smartPasteError);
  const [summarizing, setSummarizing] = useState(false);

  if (!modal) return null;

  const handleInsert = () => {
    const text = acceptSmartPaste();
    if (text) onInsert(text);
  };

  const handleSummarize = async () => {
    setSummarizing(true);
    try {
      await summarizeSmartPaste();
    } finally {
      setSummarizing(false);
    }
  };

  return (
    <div className="fixed inset-0 z-[70] flex items-end justify-center bg-[rgba(4,8,14,0.46)] px-5 pb-[152px] backdrop-blur-[8px]">
      <div
        data-smart-paste-modal
        data-smart-paste-source={modal.source}
        data-smart-paste-sink={modal.sink}
        data-smart-paste-threshold={SMART_PASTE_THRESHOLD}
        className="w-full max-w-[520px] rounded-[14px] border border-[rgba(77,184,200,0.28)] bg-[rgba(8,14,24,0.94)] p-4 shadow-[0_18px_52px_rgba(0,0,0,0.48)]"
      >
        <div className="mb-3 flex items-center gap-2">
          <div className="flex h-8 w-8 items-center justify-center rounded-[8px] border border-[rgba(77,184,200,0.26)] bg-[rgba(77,184,200,0.08)] text-[var(--accent-cyan)]">
            <ClipboardPaste size={15} />
          </div>
          <div>
            <div className="text-[13px] font-semibold text-[var(--text-primary)]">Smart Paste</div>
            <div className="mono mt-0.5 text-[10px] font-semibold uppercase tracking-[1px] text-[var(--text-secondary)]">
              {modal.characterCount.toLocaleString()} chars · {modal.source}
            </div>
          </div>
        </div>
        <div className="max-h-[120px] overflow-hidden rounded-[8px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.36)] px-3 py-2 text-[12px] font-semibold leading-[1.55] text-[var(--text-secondary)]">
          {modal.text.slice(0, 360)}
          {modal.text.length > 360 ? "..." : ""}
        </div>
        {smartPasteError && (
          <div
            data-smart-paste-error
            data-smart-paste-no-model-error={smartPasteError === SMART_PASTE_NO_MODEL_SUMMARY_ERROR}
            className="mt-3 rounded-[8px] border border-[rgba(217,144,58,0.28)] bg-[rgba(217,144,58,0.08)] px-3 py-2 text-[11.5px] font-semibold text-[var(--status-amber)]"
          >
            {smartPasteError}
          </div>
        )}
        <div className="mt-3 flex flex-wrap justify-end gap-2">
          <button
            type="button"
            data-smart-paste-action="close"
            onClick={closeSmartPaste}
            className="h-8 rounded-[7px] border border-[var(--glass-border)] px-3 text-[11px] font-semibold text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
          >
            Close
          </button>
          <button
            type="button"
            data-smart-paste-action="paste-as-is"
            onClick={handleInsert}
            className="h-8 rounded-[7px] border border-[rgba(77,184,200,0.34)] bg-[rgba(77,184,200,0.12)] px-3 text-[11px] font-semibold text-[var(--accent-cyan)]"
          >
            Paste as-is
          </button>
          <button
            type="button"
            data-smart-paste-action="attach-context"
            onClick={() => void attachSmartPasteAsContext()}
            className="h-8 rounded-[7px] border border-[rgba(77,184,200,0.34)] bg-[rgba(77,184,200,0.12)] px-3 text-[11px] font-semibold text-[var(--accent-cyan)]"
          >
            Attach as context
          </button>
          <button
            type="button"
            data-smart-paste-action="summarize-first"
            disabled={summarizing}
            onClick={() => void handleSummarize()}
            className="h-8 rounded-[7px] border border-[rgba(201,168,76,0.34)] bg-[rgba(201,168,76,0.12)] px-3 text-[11px] font-semibold text-[var(--accent-gold)] disabled:cursor-wait disabled:opacity-60"
          >
            {summarizing ? "Summarizing" : "Summarize first"}
          </button>
        </div>
      </div>
    </div>
  );
}

function BubbleIcon({ icon: Icon, title }: { icon: LucideIcon; title: string }) {
  return (
    <button
      type="button"
      title={title}
      className="flex h-[28px] w-[24px] shrink-0 items-center justify-center rounded-full bg-transparent text-[var(--text-muted)]"
    >
      <Icon size={14} />
    </button>
  );
}

function ComposerToggle({
  icon: Icon,
  title,
  active,
  onClick,
  dataKey,
}: {
  icon: LucideIcon;
  title: string;
  active: boolean;
  onClick: () => void;
  dataKey: "no-think" | "incognito";
}) {
  return (
    <button
      type="button"
      title={title}
      aria-pressed={active}
      data-composer-toggle={dataKey}
      data-active={active}
      onClick={onClick}
      className={cn(
        "flex h-[28px] w-[28px] shrink-0 items-center justify-center rounded-full border transition",
        active
          ? "border-[rgba(77,184,200,0.32)] bg-[rgba(77,184,200,0.12)] text-[var(--accent-cyan)] shadow-[0_0_12px_rgba(77,184,200,0.18)]"
          : "border-transparent bg-transparent text-[var(--text-muted)] hover:border-[var(--glass-border)] hover:text-[var(--text-primary)]",
      )}
    >
      <Icon size={14} />
    </button>
  );
}

function Chip({
  icon: Icon,
  text,
  tone,
  suffix,
  maxLabelWidth = 118,
}: {
  icon: LucideIcon;
  text: string;
  tone: Tone;
  suffix?: string;
  maxLabelWidth?: number;
}) {
  return (
    <button
      className={cn(
        "mono flex shrink-0 items-center gap-1 rounded-[9px] border border-[var(--border)] bg-[rgba(255,255,255,0.04)] px-1.5 py-1 text-[10.5px] text-[var(--text-primary)]",
        tone === "gold" && "border-[rgba(201,168,76,0.25)] bg-[rgba(201,168,76,0.07)] text-[var(--accent-gold)]",
      )}
    >
      <Icon size={11} style={{ color: toneVar[tone] }} />
      <span className="truncate" style={{ maxWidth: maxLabelWidth }}>{text}</span>
      {suffix && (
        <span className="rounded bg-[rgba(201,168,76,0.09)] px-1.5 py-px text-[8.5px] font-semibold tracking-[0.5px] text-[var(--accent-gold)]">
          {suffix}
        </span>
      )}
      <ChevronDown size={9} className="text-[var(--text-muted)]" />
    </button>
  );
}

function PermissionsChip() {
  return (
    <button className="mono flex shrink-0 items-center gap-1 rounded-[9px] border border-[var(--border)] bg-[rgba(255,255,255,0.04)] px-1.5 py-1 text-[10.5px] text-[var(--text-primary)]">
      <Shield size={11} className="text-[var(--text-secondary)]" />
      <span className="flex gap-0.5">
        <StatusDot tone="green" size={5} />
        <StatusDot tone="amber" size={5} />
        <StatusDot tone="red" size={5} />
      </span>
      <span className="text-[9.5px] tracking-[0.4px] text-[var(--text-muted)]">2·2·1</span>
      <ChevronDown size={9} className="text-[var(--text-muted)]" />
    </button>
  );
}

function ModePicker({ mode = "code", onModeChange }: { mode?: ChatMode; onModeChange?: (mode: ChatMode) => void }) {
  const [isOpen, setIsOpen] = useState(false);
  const options = [
    { mode: "caveman", label: "Caveman", description: "chat + simple tools", icon: MessageCircle, tone: "cyan" },
    { mode: "agentic", label: "Agentic Caveman", description: "agentic tool calling", icon: Grid2X2, tone: "blue" },
    { mode: "code", label: "Code Dweller", description: "coding structure", icon: Code2, tone: "gold" },
  ] as const;
  const activeOption = options.find((option) => option.mode === mode) ?? options[0];
  const caveman = mode === "agentic" || mode === "caveman";
  const Icon = activeOption.icon;
  const selectMode = (nextMode: ChatMode) => {
    onModeChange?.(nextMode);
    setIsOpen(false);
  };

  return (
    <div className="relative">
      <button
        type="button"
        aria-expanded={isOpen}
        aria-haspopup="menu"
        onClick={() => setIsOpen((value) => !value)}
        className={cn(
          "flex min-w-0 items-center gap-1.5 rounded-[12px] border px-2 py-1.5 text-left transition",
          mode === "agentic"
            ? "border-[rgba(58,123,213,0.34)] bg-[rgba(58,123,213,0.1)] text-[var(--accent-blue)] hover:border-[rgba(58,123,213,0.58)]"
            : caveman
              ? "border-[rgba(77,184,200,0.28)] bg-[rgba(77,184,200,0.08)] text-[var(--accent-cyan)] hover:border-[rgba(77,184,200,0.52)]"
              : "border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.08)] text-[var(--accent-gold)] hover:border-[rgba(201,168,76,0.52)]",
        )}
      >
        <Icon size={13} />
        <span className="max-w-[104px] truncate text-[11px] font-semibold">{activeOption.label}</span>
        <ChevronDown size={10} className={cn("transition-transform", isOpen && "rotate-180")} />
      </button>
      {isOpen && (
        <div
          role="menu"
          className="absolute bottom-[calc(100%+8px)] right-0 z-50 w-[238px] overflow-hidden rounded-[14px] border border-[var(--glass-border-hi)] bg-[rgba(8,14,24,0.92)] p-1.5 shadow-[0_18px_46px_rgba(0,0,0,0.48),0_0_0_1px_rgba(77,184,200,0.05)] backdrop-blur-[28px]"
        >
          {options.map((option) => {
            const OptionIcon = option.icon;
            const selected = option.mode === mode;
            return (
              <button
                type="button"
                key={option.mode}
                role="menuitemradio"
                aria-checked={selected}
                onClick={() => selectMode(option.mode)}
                className={cn(
                  "flex w-full items-center gap-3 rounded-[10px] px-3 py-2.5 text-left transition hover:bg-[rgba(255,255,255,0.04)]",
                  selected && "bg-[rgba(255,255,255,0.045)]",
                )}
              >
                <span
                  className="flex h-8 w-8 shrink-0 items-center justify-center rounded-[9px] border"
                  style={{
                    borderColor: toneAlpha(option.tone as Tone, selected ? 0.42 : 0.24),
                    background: toneAlpha(option.tone as Tone, selected ? 0.12 : 0.06),
                    color: toneVar[option.tone as Tone],
                  }}
                >
                  <OptionIcon size={14} />
                </span>
                <span className="min-w-0 flex-1">
                  <span className="block text-[12px] font-extrabold text-[var(--text-primary)]">{option.label}</span>
                  <span className="mono mt-0.5 block truncate text-[9.5px] tracking-[0.6px] text-[var(--text-secondary)]">
                    {option.description}
                  </span>
                </span>
                {selected && <StatusDot tone={option.tone as Tone} size={6} />}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}

function ContextRing({ active = false, onClick }: { active?: boolean; onClick?: () => void }) {
  return (
    <button
      type="button"
      title="Context, cost, session tokens"
      aria-expanded={active}
      onClick={onClick}
      className={cn(
        "relative flex h-[30px] w-[30px] items-center justify-center rounded-full transition",
        active && "bg-[rgba(61,186,110,0.07)] shadow-[0_0_14px_rgba(61,186,110,0.16)]",
      )}
    >
      <svg width="24" height="24" viewBox="0 0 24 24">
        <circle cx="12" cy="12" r="10.75" fill="none" stroke="rgba(255,255,255,0.08)" strokeWidth="2.5" />
        <circle
          cx="12"
          cy="12"
          r="10.75"
          fill="none"
          stroke="var(--status-green)"
          strokeWidth="2.5"
          strokeDasharray="67.5"
          strokeDashoffset="63.6"
          strokeLinecap="round"
          transform="rotate(-90 12 12)"
        />
        <text x="50%" y="50%" textAnchor="middle" dominantBaseline="central" fill="var(--status-green)" fontSize="8" fontFamily="JetBrains Mono" fontWeight="600">
          6
        </text>
      </svg>
    </button>
  );
}

function Dashboard({ setActiveView }: { setActiveView: (view: ViewId) => void }) {
  return (
    <div
      className="contents"
      style={
        {
          "--text-muted": "var(--text-secondary)",
          "--dashboard-muted": "var(--text-secondary)",
        } as CSSProperties
      }
    >
      <TopStrip
        title="Good evening, Adam"
        subtitle="· Lisa is idle · 4 tasks queued"
      />
      <div className="absolute bottom-0 left-[60px] right-0 top-12 grid grid-cols-[1fr_360px] gap-6 overflow-hidden p-6">
        <div className="flex min-w-0 flex-col gap-5 overflow-hidden">
          <ActiveTaskHero setActiveView={setActiveView} />
          <TaskQueue />
        </div>
        <div className="ml-[-4px] flex min-w-0 flex-col gap-5 overflow-hidden border-l border-[var(--glass-border)] pl-6">
          <SystemPanel />
          <PulsePanel />
          <RecentSessions />
        </div>
      </div>
    </div>
  );
}

function ActiveTaskHero({ setActiveView: _setActiveView }: { setActiveView: (view: ViewId) => void }) {
  return (
    <section className="rounded-2xl border border-[rgba(77,184,200,0.19)] bg-[linear-gradient(180deg,rgba(77,184,200,0.06),rgba(77,184,200,0.02))] px-[22px] py-[18px] shadow-[0_0_32px_rgba(77,184,200,0.03),inset_0_0_0_1px_rgba(77,184,200,0.03)]">
      <div className="mb-2.5 flex items-center gap-2.5">
        <StatusDot tone="green" pulse size={8} />
        <SectionLabel tone="green">active task</SectionLabel>
      </div>
      <h2 className="m-0 mb-1.5 text-[17px] font-semibold leading-[1.35] text-[var(--text-primary)]">
        Wire the agentic toggle to gate the planning skill injector
      </h2>
      <div className="mt-2.5 flex flex-wrap items-center gap-3.5">
        <span className="mono text-[10.5px] tracking-[0.3px] text-[var(--accent-gold)]">-&gt; sub-agent: code_dweller</span>
        <span className="mono text-[10.5px] text-[var(--text-muted)]">phase 1 of 3 · 34% complete</span>
      </div>
      <div className="mt-3 h-1 overflow-hidden rounded-sm bg-[rgba(255,255,255,0.05)]">
        <div className="h-full w-[34%] rounded-sm bg-[linear-gradient(90deg,var(--accent-cyan),var(--accent-blue))] shadow-[0_0_8px_rgba(77,184,200,0.38)]" />
      </div>
      <div className="mono mt-2.5 text-[10.5px] tracking-[0.2px] text-[var(--text-muted)]">
        pulse log · 4:12 ago · edited inferenceModule.ts (+24 −21)
      </div>
    </section>
  );
}

function SmallButton({
  children,
  tone,
  filled,
  onClick,
}: {
  children: ReactNode;
  tone: Tone;
  filled?: boolean;
  onClick?: () => void;
}) {
  return (
    <button
      onClick={onClick}
      className={cn("rounded-[7px] border px-3 py-1.5 text-[11px] font-semibold tracking-[0.2px]")}
      style={{
        borderColor: filled ? toneVar[tone] : toneAlpha(tone, 0.33),
        background: filled ? toneVar[tone] : "transparent",
        color: filled ? "var(--bg-base)" : toneVar[tone],
      }}
    >
      {children}
    </button>
  );
}

function TaskQueue() {
  const tasks = [
    { id: "T-02", title: "Wire injector behind feature flag", status: "queued", meta: "2 steps", tone: "muted" },
    { id: "T-03", title: "Verify cave path matches disk truth", status: "queued", meta: "4 steps · blocks on T-01", tone: "muted" },
    { id: "T-04", title: "Audit standing permissions surface", status: "delegated", meta: "delegated to research_agent · 12m ago", tone: "gold" },
    { id: "T-05", title: "Pulse: nightly memory compaction", status: "review", meta: "needs your review · 2m ago", tone: "blue" },
  ] as const;

  return (
    <section className="flex min-h-0 flex-1 flex-col gap-2.5 overflow-hidden">
      <div className="flex items-center gap-3">
        <SectionLabel>task queue</SectionLabel>
        <div className="h-px flex-1 bg-[var(--glass-border)]" />
      </div>
      <div className="flex gap-2">
        {[
          ["Queued", "3", "muted"],
          ["Delegated", "1", "gold"],
          ["Pending Review", "2", "blue"],
          ["Completed", "17", "green"],
        ].map(([label, count, tone]) => {
          const taskTone = tone as Tone;
          const chipText = taskTone === "muted" ? "var(--dashboard-muted, var(--text-muted))" : toneVar[taskTone];

          return (
            <div
              key={label}
              className="flex items-center gap-1.5 rounded-md border px-2.5 py-1"
              style={{ borderColor: toneAlpha(taskTone, 0.19), background: toneAlpha(taskTone, 0.07) }}
            >
              <span className="mono text-[9.5px] font-semibold uppercase tracking-[0.6px]" style={{ color: chipText }}>
                {label}
              </span>
              <span className="mono text-[10px] font-semibold text-[var(--text-secondary)]">{count}</span>
            </div>
          );
        })}
      </div>
      <div className="flex min-h-0 flex-1 flex-col gap-1.5 overflow-auto">
        {tasks.map((task) => (
          <div key={task.id} className="flex items-center gap-2.5 rounded-[10px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.4)] px-3.5 py-3">
            <Grid2X2 size={11} className="text-[var(--dashboard-muted,var(--text-muted))]" />
            <StatusDot tone={task.tone as Tone} size={6} />
            <span className="mono text-[10px] tracking-[0.5px] text-[var(--dashboard-muted,var(--text-muted))]">{task.id}</span>
            <span className="min-w-0 flex-1 truncate text-[13px] text-[var(--text-primary)]">{task.title}</span>
          </div>
        ))}
      </div>
    </section>
  );
}

function SystemPanel() {
  return (
    <PanelBlock label="system">
      <MetricBar label="GPU 1 · RTX 4090" used="18.2" total="24 GB" pct={76} tone="cyan" />
      <MetricBar label="GPU 2 · RTX 3090" used="9.4" total="24 GB" pct={39} tone="blue" />
      <MetricBar label="Context" used="8.2k" total="128k" pct={6} tone="gold" />
    </PanelBlock>
  );
}

function PulsePanel() {
  return (
    <PanelBlock label="pulse log" pulse>
      {[
        ["4:12 ago", "edited inferenceModule.ts (+24 -21)"],
        ["11m ago", "compacted session · saved 4.2k tokens"],
        ["38m ago", "nightly memory pulse · 3 facts added"],
        ["2h ago", "standing perm: granted write to the_cave"],
      ].map(([time, text]) => (
        <div key={time} className="flex gap-2.5 text-[11.5px] leading-[1.4]">
          <span className="mono w-[60px] shrink-0 text-[9.5px] tracking-[0.3px] text-[var(--text-muted)]">{time}</span>
          <span className="text-[var(--text-secondary)]">{text}</span>
        </div>
      ))}
    </PanelBlock>
  );
}

function RecentSessions() {
  const refreshToken = useChatStore((state) => state.sessionListRefreshToken);
  const listSessions = useChatStore((state) => state.listSessions);
  const loadSessionById = useChatStore((state) => state.loadSessionById);
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);

  useEffect(() => {
    let cancelled = false;
    void listSessions().then((nextSessions) => {
      if (!cancelled) setSessions(nextSessions.slice(0, 3));
    });
    return () => {
      cancelled = true;
    };
  }, [listSessions, refreshToken]);

  return (
    <PanelBlock label="recent sessions" right="View all ->">
      {sessions.map((session) => (
        <button
          key={session.sessionId}
          onClick={() => void loadSessionById(session.sessionId)}
          data-session-row
          data-session-id={session.sessionId}
          data-session-updated-at={session.updatedAt}
          className="rounded-lg border border-[var(--glass-border)] bg-[rgba(20,34,54,0.4)] px-3 py-2.5 text-left"
        >
          <div className="mb-1 flex items-center gap-2">
            <span className="mono text-[9px] font-semibold uppercase tracking-[0.7px] text-[var(--accent-gold)]">Session</span>
            <span title={session.updatedAt} className="ml-auto mono text-[9.5px] text-[var(--text-muted)]">
              {formatSessionTimestamp(session.updatedAt)}
            </span>
          </div>
          <div className="text-[12.5px] leading-[1.4] text-[var(--text-primary)]">{session.title}</div>
          <div className="mono mt-1 text-[9.5px] text-[var(--text-muted)]">{formatSessionTokenCount(session.tokenCount)} tokens</div>
        </button>
      ))}
      {sessions.length === 0 && (
        <div className="mono rounded-lg border border-[var(--glass-border)] bg-[rgba(20,34,54,0.24)] px-3 py-4 text-center text-[10.5px] tracking-[0.6px] text-[var(--text-muted)]">
          No saved sessions
        </div>
      )}
    </PanelBlock>
  );
}

function PanelBlock({
  label,
  children,
  pulse,
  right,
}: {
  label: string;
  children: ReactNode;
  pulse?: boolean;
  right?: string;
}) {
  return (
    <section>
      <div className="mb-3 flex items-center gap-2">
        <SectionLabel>{label}</SectionLabel>
        <div className="h-px flex-1 bg-[var(--glass-border)]" />
        {pulse && <StatusDot tone="blue" pulse size={5} />}
        {right && <span className="mono text-[10px] text-[var(--text-muted)]">{right}</span>}
      </div>
      <div className="flex flex-col gap-2">{children}</div>
    </section>
  );
}

function MetricBar({ label, used, total, pct, tone }: { label: string; used: string; total: string; pct: number; tone: Tone }) {
  return (
    <div>
      <div className="mb-1.5 flex justify-between">
        <span className="mono text-[10.5px] tracking-[0.2px] text-[var(--text-secondary)]">{label}</span>
        <span className="mono text-[10.5px] text-[var(--text-secondary)]">
          {used} / {total}
        </span>
      </div>
      <div className="h-1.5 overflow-hidden rounded-[3px] bg-[rgba(255,255,255,0.04)]">
        <div className="h-full rounded-[3px]" style={{ width: `${pct}%`, background: toneVar[tone], boxShadow: `0 0 6px ${toneVar[tone]}60` }} />
      </div>
    </div>
  );
}

type MccTab = "Local" | "Explorer" | "Frontier" | "Integrations";

function ModelCenter({ setActiveView }: { setActiveView: (view: ViewId) => void }) {
  const [activeTab, setActiveTab] = useState<MccTab>("Local");

  return (
    <div className="absolute inset-0 z-40 flex min-h-0 overflow-hidden bg-[var(--bg-base)]">
      <LeftRail activeView="models" setActiveView={setActiveView} />
      <div className="ml-[60px] flex min-w-0 flex-1 flex-col overflow-hidden">
        <header className="flex h-16 shrink-0 items-center gap-5 bg-[rgba(8,14,24,0.35)] px-5">
          <div
            data-session-title="Model Control Center"
            className="min-w-[260px] text-[14.5px] font-semibold text-[var(--text-primary)]"
          >
            Model Control Center
          </div>
          <MccTabs activeTab={activeTab} onChange={setActiveTab} />
          <div className="ml-auto flex items-center gap-2 rounded-lg bg-[rgba(61,186,110,0.04)] px-3 py-2">
            <StatusDot tone="green" pulse size={6} />
            <span className="mono text-[11px] font-semibold text-[var(--status-green)]">gpt-oss-120b · loaded</span>
          </div>
        </header>
        <MccPanel activeTab={activeTab} />
      </div>
    </div>
  );
}

function MccPanel({ activeTab }: { activeTab: MccTab }) {
  if (activeTab === "Local") return <MccLocalView />;
  if (activeTab === "Explorer") return <MccExplorerView />;
  if (activeTab === "Frontier") return <MccFrontierView />;
  return <MccIntegrationsView />;
}

function MccTabs({ activeTab, onChange }: { activeTab: MccTab; onChange: (tab: MccTab) => void }) {
  const tabs: MccTab[] = ["Local", "Explorer", "Frontier", "Integrations"];

  return (
    <div className="grid h-8 w-[280px] grid-cols-4 rounded-[9px] border border-[var(--border)] bg-[rgba(8,14,24,0.34)] p-1">
      {tabs.map((tab) => (
        <button
          key={tab}
          type="button"
          onClick={() => onChange(tab)}
          className={cn(
            "rounded-[6px] border-0 bg-transparent text-[11px] font-semibold text-[var(--text-muted)] transition",
            activeTab === tab && "bg-[rgba(212,228,247,0.08)] text-[var(--text-primary)] shadow-[inset_0_0_0_1px_rgba(77,184,200,0.18)]",
          )}
        >
          {tab}
        </button>
      ))}
    </div>
  );
}

function MccLocalView() {
  const models = [
    { name: "gpt-oss-120b", size: "64.0 GB", tag: "MXFP4", meta: "loaded · now", active: true },
    { name: "qwen3-235b-a22b", size: "142 GB", tag: "Q4_K_M", meta: "2 days ago" },
    { name: "llama-3.3-70b", size: "42.5 GB", tag: "Q5_K_M", meta: "last week" },
    { name: "deepseek-coder-v2-lite", size: "14.2 GB", tag: "Q6_K", meta: "last week" },
    { name: "phi-4-14b", size: "8.4 GB", tag: "Q5_K_M", meta: "3 weeks ago" },
    { name: "qwen2.5-coder-32b", size: "20.0 GB", tag: "Q5_K_M", meta: "last month" },
    { name: "mistral-large-2", size: "70.6 GB", tag: "Q4_K_M", meta: "last month" },
  ];

  return (
    <div className="grid min-h-0 flex-1 grid-cols-[284px_minmax(0,1fr)] overflow-hidden">
      <aside className="min-h-0 p-2">
        <div className="flex h-full flex-col overflow-hidden rounded-[16px] border border-[var(--glass-border-hi)] bg-[rgba(20,34,54,0.5)] shadow-[0_18px_44px_rgba(0,0,0,0.28)]">
          <div className="flex items-center gap-2 px-3 py-3">
            <Folder size={13} className="text-[var(--accent-cyan)]" />
            <span className="mono text-[10px] font-semibold uppercase tracking-[2px] text-[var(--text-secondary)]">Local Models</span>
            <span className="mono ml-auto text-[10px] text-[var(--text-muted)]">7</span>
          </div>
          <label className="mx-2 mb-2 flex h-9 items-center gap-2 rounded-[8px] border border-[var(--border)] bg-[rgba(8,14,24,0.34)] px-3">
            <Search size={12} className="shrink-0 text-[var(--text-muted)]" />
            <input placeholder="Search models..." className="min-w-0 flex-1 border-0 bg-transparent text-[11.5px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]" />
          </label>
          <div className="rail-scroll flex-1 overflow-auto px-2 pb-3">
          {models.map((model) => (
            <button
              key={model.name}
              className={cn(
                "mb-1.5 w-full rounded-[8px] border px-3 py-2.5 text-left transition",
                model.active
                  ? "border-[rgba(77,184,200,0.3)] bg-[rgba(77,184,200,0.08)]"
                  : "border-transparent bg-transparent hover:bg-[rgba(77,184,200,0.04)]",
              )}
            >
              <div className="flex items-center gap-2">
                {model.active && <StatusDot tone="green" pulse size={5} />}
                <span className="mono min-w-0 flex-1 truncate text-[11px] font-bold text-[var(--text-primary)]">{model.name}</span>
                <Badge tone="blue">{model.tag}</Badge>
              </div>
              <div className="mono mt-1.5 flex items-center justify-between text-[9.5px] text-[var(--text-muted)]">
                <span>{model.size}</span>
                <span>{model.meta}</span>
              </div>
            </button>
          ))}
          </div>
        </div>
      </aside>
      <section className="min-h-0 overflow-auto px-7 py-6">
        <div className="mb-5 flex items-center gap-3">
          <h1 className="m-0 text-[18px] font-bold text-[var(--text-primary)]">gpt-oss-120b</h1>
          <Badge tone="blue">GGUF</Badge>
          <span className="mono text-[10px] text-[var(--text-muted)]">64.0 GB · 65 layers · 262,144 ctx · KV 256/256</span>
          <span className="ml-auto" />
          <SmallButton tone="blue">Save</SmallButton>
          <SmallButton tone="gold" filled>Load Model</SmallButton>
        </div>
        <div className="mono mb-5 text-[10px] text-[var(--text-secondary)]">/models/gpt-oss/gpt-oss-120b-mxfp4-00001-of-00002.gguf</div>
        <div className="grid max-w-[1720px] grid-cols-[minmax(0,1fr)_560px] gap-5">
          <div className="col-span-full flex min-w-0 flex-col gap-4">
            <MccCard title="Projected VRAM Allocation">
              <MccMeter label="NVIDIA GeForce RTX 5070 Ti · 15.92 GB" value="12.9 / 15.9200 GB" pct={78} />
              <p className="mono m-0 mt-[-8px] text-[10px] text-[var(--text-muted)]">Projected: weights 9.0 GB · KV + overhead 3.8 GB</p>
              <MccMeter label="NVIDIA GeForce RTX 3080 · 10.00 GB" value="7.2 / 10.0000 GB" pct={72} />
              <p className="mono m-0 mt-[-8px] text-[10px] text-[var(--text-muted)]">Projected: weights 5.0 GB · KV + overhead 2.1 GB</p>
              <p className="mono m-0 pt-1 text-[10px] text-[var(--text-muted)]">Projected total includes weights, KV cache, compute buffers, and recurrent state overhead.</p>
            </MccCard>
            <MccCard title="GPU Offload">
              <div className="mb-3 flex items-center justify-between">
                <span className="mono text-[10px] text-[var(--text-secondary)]">50 / 65 layers</span>
                <span className="mono text-[10px] text-[var(--text-secondary)]">split across GPUs</span>
              </div>
              <div className="grid h-4 grid-cols-[repeat(65,minmax(0,1fr))] gap-0.5">
                {Array.from({ length: 65 }).map((_, index) => (
                  <div key={index} className={index < 32 ? "bg-[var(--accent-gold)]" : index < 50 ? "bg-[var(--accent-blue)]" : "bg-[rgba(255,255,255,0.06)]"} />
                ))}
              </div>
              <input type="range" min={0} max={65} defaultValue={50} className="mt-3 w-full accent-[var(--accent-gold)]" />
              <div className="mono mt-2 flex flex-wrap gap-4 text-[10px] text-[var(--text-secondary)]">
                <span className="flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-[2px] bg-[var(--accent-gold)]" /> NVIDIA GeForce RTX 5070 Ti · 32</span>
                <span className="flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-[2px] bg-[var(--accent-blue)]" /> NVIDIA GeForce RTX 3080 · 18</span>
                <span className="flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-[2px] border border-[var(--border)] bg-[rgba(8,14,24,0.7)]" /> CPU · 15</span>
              </div>
            </MccCard>
          </div>
          <MccContextPanel />
          <MccGenerationPanel />
        </div>
      </section>
    </div>
  );
}

function MccCard({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="rounded-[12px] border border-[var(--border)] bg-[rgba(13,27,46,0.58)] p-4">
      <div className="mono mb-4 text-[10px] font-semibold uppercase tracking-[1.5px] text-[var(--text-muted)]">{title}</div>
      <div className="flex flex-col gap-3">{children}</div>
    </section>
  );
}

function MccMeter({ label, value, pct }: { label: string; value: string; pct: number }) {
  return (
    <div>
      <div className="mono mb-1.5 flex items-center justify-between text-[10px] text-[var(--text-secondary)]">
        <span>{label}</span>
        <span>{value}</span>
      </div>
      <div className="h-1.5 rounded-full bg-[rgba(255,255,255,0.06)]">
        <div className="h-full rounded-full bg-[var(--accent-gold)] shadow-[0_0_8px_rgba(201,168,76,0.38)]" style={{ width: `${pct}%` }} />
      </div>
    </div>
  );
}

function MccSelect({ label, value }: { label: string; value: string }) {
  return (
    <label className="block">
      <span className="mono mb-1.5 block text-[10px] font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">{label}</span>
      <select defaultValue={value} className="h-9 w-full rounded-[8px] border border-[var(--border)] bg-[rgba(20,34,54,0.72)] px-3 text-[12px] font-semibold text-[var(--text-primary)] outline-none">
        <option>{value}</option>
        <option>q6_K</option>
        <option>q4_0</option>
        <option>None</option>
      </select>
    </label>
  );
}

function MccContextPanel() {
  return (
    <MccCard title="Context Size">
      <div className="grid grid-cols-[1fr_96px] items-center gap-4">
        <div>
          <div className="mono mb-2 text-[12px] font-semibold text-[var(--text-primary)]">102,400 tokens</div>
          <input type="range" min={0} max={262144} defaultValue={102400} className="w-full accent-[var(--accent-gold)]" />
        </div>
        <input defaultValue="102400" className="h-8 rounded-[7px] border border-[var(--border)] bg-[rgba(20,34,54,0.72)] px-2 text-right text-[12px] font-semibold text-[var(--text-primary)] outline-none" />
      </div>
      <p className="mono m-0 text-[10px] text-[var(--text-muted)]">~20.07 GB projected total · max 206,848 tokens (577 MiB safety buffer)</p>
      <div className="my-1 h-px bg-[rgba(77,184,200,0.08)]" />
      <MccToggleRow label="Flash Attention" on />
      <div className="mono text-[10px] font-semibold uppercase tracking-[1.2px] text-[var(--text-muted)]">KV Cache</div>
      <div className="grid grid-cols-[1fr_1fr] gap-3">
        <MccSelect label="K Cache" value="q8_0" />
        <MccSelect label="V Cache" value="q8_0" />
      </div>
      <div className="my-1 h-px bg-[rgba(77,184,200,0.08)]" />
      <div className="grid grid-cols-2 gap-3">
        <MccSelect label="MMProj" value="None" />
        <MccSelect label="Embedding" value="None" />
      </div>
      <details className="group mt-1" open>
        <summary className="mono flex cursor-pointer list-none items-center gap-2 py-2 text-[10.5px] font-semibold uppercase tracking-[0.7px] text-[var(--text-secondary)]">
          <ChevronDown size={12} className="transition-transform group-open:rotate-0" />
          Advanced Settings
        </summary>
        <div className="grid grid-cols-2 gap-x-5 gap-y-2 pt-1">
          <div>
            <div className="mono mb-1 text-[10px] font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">Performance</div>
            <MccFieldRow label="Batch Size" value="2048" />
            <MccFieldRow label="Micro Batch Size" value="512" />
            <p className="mono m-0 text-[9.5px] text-[var(--text-muted)]">GPU kernel batch - higher = faster prompt processing</p>
          </div>
          <div>
            <div className="mono mb-1 text-[10px] font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">Multi-GPU</div>
            <MccFieldRow label="NVIDIA GeForce RTX 5070 Ti" value="0.61" />
            <MccFieldRow label="NVIDIA GeForce RTX 3080" value="0.34" />
            <p className="mono m-0 text-[9.5px] text-[var(--accent-gold)]">Values must sum to 1.0</p>
          </div>
          <div>
            <div className="mono mb-1 mt-2 text-[10px] font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">Memory</div>
            <MccToggleRow label="mmap" on />
            <MccToggleRow label="Keep in memory" caption="(mlock)" />
          </div>
          <div>
            <div className="mono mb-1 mt-2 text-[10px] font-semibold uppercase tracking-[1.1px] text-[var(--text-muted)]">Compute</div>
            <MccFieldRow label="Threads" value="Auto" />
            <MccFieldRow label="Seed" value="-1 (ran" />
            <MccToggleRow label="Embedding Mode" />
          </div>
        </div>
      </details>
    </MccCard>
  );
}

function MccFieldRow({ label, value }: { label: string; value: string }) {
  return (
    <label className="flex items-center gap-3 py-1.5">
      <span className="min-w-0 flex-1 text-[12px] font-semibold text-[var(--text-primary)]">{label}</span>
      <input defaultValue={value} className="h-8 w-24 rounded-[7px] border border-[var(--border)] bg-[rgba(20,34,54,0.72)] px-2 text-right text-[12px] font-semibold text-[var(--text-primary)] outline-none" />
    </label>
  );
}

function MccToggleRow({ label, caption, on = false }: { label: string; caption?: string; on?: boolean }) {
  return (
    <div className="flex items-center gap-2 py-2">
      <span className="text-[12px] font-semibold text-[var(--text-primary)]">{label}</span>
      {caption && <span className="mono text-[10px] text-[var(--text-muted)]">{caption}</span>}
      <span className="ml-auto" />
      <MccSwitch on={on} />
    </div>
  );
}

function MccSwitch({ on }: { on: boolean }) {
  return (
    <span
      className="relative inline-block h-5 w-9 shrink-0 rounded-[10px]"
      style={{
        background: on ? "var(--accent-gold)" : "rgba(255,255,255,0.1)",
        boxShadow: on ? "0 0 10px rgba(201,168,76,0.28)" : "none",
      }}
    >
      <span className="absolute top-0.5 h-4 w-4 rounded-full bg-[var(--bg-base)] transition-[left]" style={{ left: on ? 18 : 2 }} />
    </span>
  );
}

function MccGenerationPanel() {
  const rows = [
    ["Max Tokens", "262144"],
    ["Top K", "40"],
    ["Top P", "0.95"],
    ["Min P", "0.05"],
    ["Repeat Penalty", "1.1"],
    ["Presence Penalty", "0"],
  ];

  return (
    <aside className="sticky top-0 h-fit rounded-[12px] border border-[var(--border)] bg-[rgba(13,27,46,0.62)] p-4">
      <div className="mono mb-4 text-[10px] font-semibold uppercase tracking-[1.5px] text-[var(--text-muted)]">Generation</div>
      <div className="flex flex-col gap-3">
        <label className="grid grid-cols-[1fr_82px] items-center gap-3">
          <span className="text-[12.5px] font-semibold text-[var(--text-primary)]">Temperature</span>
          <input defaultValue="1" className="h-7 rounded-[7px] border border-[var(--border)] bg-[rgba(20,34,54,0.75)] px-2 text-right text-[12px] font-semibold text-[var(--text-primary)] outline-none" />
        </label>
        <input type="range" min={0} max={2} step={0.01} defaultValue={1} className="w-full accent-[var(--accent-gold)]" />
        {rows.map(([label, value]) => (
          <label key={label} className="grid grid-cols-[1fr_82px] items-center gap-3">
            <span className="text-[12.5px] font-semibold text-[var(--text-primary)]">{label}</span>
            <input defaultValue={value} className="h-7 rounded-[7px] border border-[var(--border)] bg-[rgba(20,34,54,0.75)] px-2 text-right text-[12px] font-semibold text-[var(--text-primary)] outline-none" />
          </label>
        ))}
        <input defaultValue="Stop strings, comma separated" className="mt-1 h-8 rounded-[7px] border border-[var(--border)] bg-[rgba(20,34,54,0.75)] px-3 text-center text-[11px] font-semibold text-[var(--text-primary)] outline-none" />
      </div>
    </aside>
  );
}

type ExplorerModel = {
  brand: Tone;
  letter: string;
  name: string;
  family: string;
  desc: string;
  caps: Array<"vision" | "tools" | "reasoning">;
  quant: string;
  vram: string;
  tag: string;
};

const explorerModels: ExplorerModel[] = [
  {
    brand: "green",
    letter: "N",
    name: "Nemotron 3 Nano Omni 30B",
    family: "Nemotron",
    desc: "Omni model for text, image, audio, and video workflows. 30B total, 3B active, with long context and agent-friendly tool use.",
    caps: ["vision", "tools", "reasoning"],
    quant: "UD-Q4_K_XL",
    vram: "25.0 GB VRAM",
    tag: "GPU Only",
  },
  {
    brand: "cyan",
    letter: "Q",
    name: "Qwen3.6 27B",
    family: "Qwen3.6",
    desc: "Dense coding model with vision support, strong repository reasoning, and thinking preservation across turns.",
    caps: ["vision", "tools", "reasoning"],
    quant: "UD-Q4_K_XL",
    vram: "18.0 GB VRAM",
    tag: "Recommended",
  },
  {
    brand: "blue",
    letter: "Q",
    name: "Qwen3.6 35B-A3B",
    family: "Qwen3.6",
    desc: "MoE model tuned for agentic coding, vision, and long-context work. 35B total with 3B active parameters.",
    caps: ["vision", "tools", "reasoning"],
    quant: "UD-Q4_K_XL",
    vram: "22.2 GB VRAM",
    tag: "GPU Only",
  },
  {
    brand: "gold",
    letter: "L",
    name: "LFM2 24B",
    family: "LFM2",
    desc: "Hybrid architecture built for efficient local and edge use with fast tool-oriented generation.",
    caps: ["vision", "tools"],
    quant: "Q4_K_M",
    vram: "14.4 GB VRAM",
    tag: "Fits Local",
  },
  {
    brand: "amber",
    letter: "G",
    name: "GLM-4.7 Flash",
    family: "GLM",
    desc: "Fast MoE deployment model with practical coding, tool use, and agent orchestration strengths.",
    caps: ["vision", "tools", "reasoning"],
    quant: "Q4_K_M",
    vram: "10.0 GB VRAM",
    tag: "Fast",
  },
];

function MccExplorerView() {
  return (
    <section className="min-h-0 flex-1 overflow-auto px-6 py-5">
      <div className="mb-4 flex items-center gap-3 rounded-[10px] border border-[rgba(58,123,213,0.22)] bg-[rgba(58,123,213,0.05)] px-4 py-3">
        <Cpu size={13} className="text-[var(--accent-blue)]" />
        <SectionLabel tone="blue">Detected VRAM · 25.9 GB Total</SectionLabel>
        <span className="ml-auto mono text-[10px] text-[var(--text-muted)]">recommended GGUF models</span>
      </div>
      <div className="mb-4 grid grid-cols-[minmax(0,1fr)_200px_180px] gap-3">
        <label className="flex h-10 min-w-0 items-center gap-2 rounded-[10px] border border-[var(--border)] bg-[rgba(13,27,46,0.6)] px-3">
          <Search size={13} className="shrink-0 text-[var(--text-muted)]" />
          <input placeholder="Search HuggingFace GGUF models..." className="min-w-0 flex-1 border-0 bg-transparent text-[12.5px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]" />
        </label>
        <MccSelect label="Capability" value="Vision + Tools" />
        <MccSelect label="Sort" value="Recommended" />
      </div>
      <div className="grid grid-cols-[minmax(0,1fr)_300px] gap-5">
        <div className="flex min-w-0 flex-col gap-3">
          {explorerModels.map((model) => (
            <ExplorerModelCard key={model.name} model={model} />
          ))}
        </div>
        <aside className="sticky top-0 h-fit rounded-[12px] border border-[var(--border)] bg-[rgba(13,27,46,0.62)] p-4">
          <SectionLabel>Explorer Filters</SectionLabel>
          <div className="mt-4 flex flex-col gap-3">
            <MccFilterRow label="Fits detected VRAM" count="4" active />
            <MccFilterRow label="Vision capable" count="5" active />
            <MccFilterRow label="Tool use" count="5" active />
            <MccFilterRow label="CPU fallback" count="2" />
          </div>
          <div className="my-4 h-px bg-[rgba(77,184,200,0.09)]" />
          <SectionLabel tone="gold">Download Queue</SectionLabel>
          <div className="mt-3 rounded-[10px] border border-[rgba(201,168,76,0.18)] bg-[rgba(201,168,76,0.06)] p-3">
            <div className="text-[12px] font-semibold text-[var(--text-primary)]">Qwen3.6 27B</div>
            <div className="mono mt-1 text-[10px] text-[var(--text-muted)]">UD-Q4_K_XL · 18.0 GB</div>
            <MccMeter label="downloaded" value="42%" pct={42} />
          </div>
        </aside>
      </div>
    </section>
  );
}

function ExplorerModelCard({ model }: { model: ExplorerModel }) {
  const Icon = { vision: Eye, tools: Settings, reasoning: Brain };

  return (
    <article className="grid grid-cols-[42px_minmax(0,1fr)_auto] items-start gap-4 rounded-[12px] border border-[var(--border)] bg-[rgba(13,27,46,0.52)] p-4">
      <div className="flex h-10 w-10 items-center justify-center rounded-[8px] border text-[15px] font-bold" style={{ borderColor: toneAlpha(model.brand, 0.45), background: toneAlpha(model.brand, 0.14), color: toneVar[model.brand] }}>
        {model.letter}
      </div>
      <div className="min-w-0">
        <div className="mb-1 flex flex-wrap items-center gap-2">
          <h2 className="m-0 text-[14px] font-semibold text-[var(--text-primary)]">{model.name}</h2>
          <Badge tone={model.brand}>{model.family}</Badge>
        </div>
        <p className="m-0 text-[12px] leading-5 text-[var(--text-secondary)]">{model.desc}</p>
        <div className="mt-3 flex flex-wrap items-center gap-2">
          {model.caps.map((cap) => {
            const CapIcon = Icon[cap];
            return (
              <span key={cap} title={cap} className="flex h-6 w-6 items-center justify-center rounded-md border" style={{ borderColor: toneAlpha("gold", 0.25), background: toneAlpha("gold", 0.08), color: toneVar.gold }}>
                <CapIcon size={12} />
              </span>
            );
          })}
          <Badge tone="gold">{model.quant}</Badge>
          <span className="mono text-[10.5px] text-[var(--text-secondary)]">{model.vram}</span>
          <Badge tone="green">{model.tag}</Badge>
        </div>
      </div>
      <div className="flex flex-col items-end gap-2">
        <SmallButton tone="blue">
          <span className="inline-flex items-center gap-1.5"><ExternalLink size={10} /> Model Card</span>
        </SmallButton>
        <SmallButton tone="gold" filled>Download</SmallButton>
      </div>
    </article>
  );
}

function MccFilterRow({ label, count, active = false }: { label: string; count: string; active?: boolean }) {
  return (
    <button className="flex items-center gap-3 rounded-[8px] border px-3 py-2 text-left" style={{ borderColor: active ? toneAlpha("cyan", 0.25) : "var(--border)", background: active ? toneAlpha("cyan", 0.07) : "rgba(20,34,54,0.35)" }}>
      <span className="h-3.5 w-3.5 rounded-[4px] border" style={{ borderColor: active ? toneVar.cyan : "var(--border)", background: active ? toneVar.cyan : "transparent" }} />
      <span className="flex-1 text-[12px] font-semibold text-[var(--text-primary)]">{label}</span>
      <span className="mono text-[10px] text-[var(--text-muted)]">{count}</span>
    </button>
  );
}

type FrontierProvider = {
  brand: Tone;
  letter: string;
  name: string;
  desc: string;
  status: "connected" | "disconnected";
  inputLabel?: string;
  account?: string;
  note?: string;
  expert?: boolean;
};

const frontierProviders: FrontierProvider[] = [
  { brand: "amber", letter: "A", name: "Anthropic", desc: "Claude Sonnet and Opus", status: "disconnected", inputLabel: "Anthropic API key" },
  { brand: "green", letter: "O", name: "OpenAI", desc: "GPT models via API key", status: "disconnected", inputLabel: "OpenAI API key", note: "Token count is estimated for providers that do not expose tokenizer APIs." },
  { brand: "blue", letter: "G", name: "Google", desc: "Gemini models", status: "disconnected", inputLabel: "Google API key" },
  { brand: "gold", letter: "R", name: "OpenRouter", desc: "Hosted frontier router", status: "connected", account: "358 models available in the switcher", note: "Routing spans multiple providers, so token counts are estimated per selected model." },
  { brand: "cyan", letter: "C", name: "ChatGPT Subscription", desc: "Device Flow sign-in for an existing Plus or Pro plan", status: "connected", account: "Plus or Pro subscription connected", expert: true },
];

function MccFrontierView() {
  return (
    <section className="min-h-0 flex-1 overflow-auto px-7 py-6">
      <div className="mb-5">
        <h1 className="m-0 text-[18px] font-semibold text-[var(--text-primary)]">Frontier Models</h1>
        <p className="m-0 mt-1 max-w-[760px] text-[12.5px] leading-5 text-[var(--text-muted)]">Connect API keys or an existing subscription while keeping local models as the default runtime.</p>
      </div>
      <div className="grid max-w-[1180px] grid-cols-[minmax(0,1fr)_320px] gap-5">
        <div className="flex min-w-0 flex-col gap-3">
          {frontierProviders.map((provider) => (
            <FrontierProviderCard key={provider.name} provider={provider} />
          ))}
        </div>
        <aside className="h-fit rounded-[12px] border border-[var(--border)] bg-[rgba(13,27,46,0.62)] p-4">
          <SectionLabel tone="cyan">Routing Policy</SectionLabel>
          <div className="mt-4 flex flex-col gap-3">
            <MccSelect label="Default" value="Local first" />
            <MccSelect label="Fallback" value="OpenRouter" />
            <MccSelect label="Reasoning" value="Medium" />
          </div>
          <div className="mt-4 rounded-[10px] border border-[rgba(77,184,200,0.16)] bg-[rgba(77,184,200,0.05)] p-3">
            <div className="flex items-center gap-2">
              <Shield size={13} className="text-[var(--accent-cyan)]" />
              <span className="text-[12px] font-semibold text-[var(--text-primary)]">Key Storage</span>
            </div>
            <p className="m-0 mt-2 text-[11.5px] leading-5 text-[var(--text-secondary)]">Provider credentials are treated as app settings and surfaced here only as connection state.</p>
          </div>
        </aside>
      </div>
    </section>
  );
}

function FrontierProviderCard({ provider }: { provider: FrontierProvider }) {
  const connected = provider.status === "connected";

  return (
    <article className="rounded-[12px] border p-4" style={{ borderColor: connected ? toneAlpha(provider.brand, 0.32) : "var(--border)", background: connected ? toneAlpha(provider.brand, 0.06) : "rgba(13,27,46,0.5)" }}>
      <div className="flex items-start gap-3">
        <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-[8px] border text-[15px] font-bold" style={{ borderColor: toneAlpha(provider.brand, 0.45), background: toneAlpha(provider.brand, 0.14), color: toneVar[provider.brand] }}>
          {provider.letter}
        </div>
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="m-0 text-[13.5px] font-semibold text-[var(--text-primary)]">{provider.name}</h2>
            {provider.expert && <Badge tone="blue">Expert Setup</Badge>}
          </div>
          <p className="m-0 mt-1 text-[11.5px] text-[var(--text-muted)]">{provider.desc}</p>
          <div className="mt-2 flex items-center gap-2">
            <StatusDot tone={connected ? provider.brand : "muted"} pulse={connected} size={5} />
            <span className="mono text-[10.5px]" style={{ color: connected ? toneVar[provider.brand] : toneVar.muted }}>{connected ? provider.account : "Not connected"}</span>
          </div>
        </div>
        <div className="flex gap-2">
          {connected && <SmallButton tone="blue">Update Key</SmallButton>}
          <SmallButton tone={provider.brand} filled={!connected}>{connected ? "Disconnect" : "Connect"}</SmallButton>
        </div>
      </div>
      {!connected && provider.inputLabel && (
        <input placeholder={provider.inputLabel} className="mt-3 h-9 w-full rounded-[8px] border border-[var(--border)] bg-[rgba(8,14,24,0.55)] px-3 text-[12px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]" />
      )}
      {provider.expert && (
        <div className="mt-3 grid grid-cols-[160px_1fr] items-center gap-3 pl-12">
          <MccSelect label="Reasoning" value="Medium" />
          <span className="mono text-[10px] text-[var(--text-muted)]">applies to reasoning-capable subscription models</span>
        </div>
      )}
      {provider.note && <p className="mono m-0 mt-3 pl-12 text-[10px] leading-5 text-[var(--text-muted)]">{provider.note}</p>}
    </article>
  );
}

type IntegrationItem = {
  brand: Tone;
  letter: string;
  name: string;
  desc: string;
  status: "connected" | "disconnected" | "builtin";
  account?: string;
};

const integrationGroups: Array<{ title: string; subtitle: string; items: IntegrationItem[] }> = [
  {
    title: "TTS",
    subtitle: "Speak responses out loud. One engine active at a time.",
    items: [
      { brand: "cyan", letter: "F", name: "FasterQwen3TTS", desc: "Local GPU voice pipeline", status: "connected", account: "pipeline active · GPU 1" },
      { brand: "blue", letter: "K", name: "Kokoro", desc: "Low overhead local voices", status: "disconnected" },
      { brand: "gold", letter: "P", name: "Piper", desc: "CPU voice synthesis", status: "disconnected" },
    ],
  },
  {
    title: "Messaging",
    subtitle: "Bridge Lisa into external chat surfaces.",
    items: [
      { brand: "green", letter: "W", name: "WhatsApp", desc: "Business API bridge", status: "disconnected" },
      { brand: "blue", letter: "T", name: "Telegram", desc: "Bot API bridge", status: "connected", account: "@codedweller_bot" },
      { brand: "cyan", letter: "D", name: "Discord", desc: "Bot and webhook bridge", status: "disconnected" },
    ],
  },
  {
    title: "Plugins",
    subtitle: "Boundary-crossing capabilities that extend the app.",
    items: [
      { brand: "cyan", letter: "B", name: "Browser Controller", desc: "Bundled browser automation", status: "connected", account: "runtime active" },
      { brand: "red", letter: "T", name: "Terminal Access", desc: "Workspace command execution", status: "connected", account: "workspace scoped" },
      { brand: "muted", letter: "G", name: "GitHub", desc: "PRs, issues, and code", status: "disconnected" },
    ],
  },
  {
    title: "Skills",
    subtitle: "Composable behavior packs available to the assistant.",
    items: [
      { brand: "blue", letter: "/", name: "/compact", desc: "Session compaction", status: "builtin" },
      { brand: "gold", letter: "P", name: "Planning", desc: "Decompose work into steps", status: "connected", account: "confidence 0.84" },
      { brand: "cyan", letter: "R", name: "Research", desc: "Web and corpus search", status: "connected", account: "confidence 0.91" },
    ],
  },
];

function MccIntegrationsView() {
  return (
    <section className="min-h-0 flex-1 overflow-auto px-6 py-5">
      <div className="mb-5 flex gap-1 border-b border-[var(--border)]">
        {["TTS", "Messaging", "Plugins", "Skills"].map((tab, index) => (
          <button key={tab} className={cn("border-0 bg-transparent px-4 py-2 text-[12px] font-semibold", index === 0 ? "border-b-2 border-[var(--accent-cyan)] text-[var(--accent-cyan)]" : "text-[var(--text-muted)]")}>
            {tab}
          </button>
        ))}
      </div>
      <div className="grid max-w-[1180px] grid-cols-2 gap-6">
        {integrationGroups.map((group) => (
          <IntegrationGroup key={group.title} group={group} />
        ))}
      </div>
    </section>
  );
}

function IntegrationGroup({ group }: { group: (typeof integrationGroups)[number] }) {
  return (
    <section>
      <div className="mb-3">
        <SectionLabel>{group.title}</SectionLabel>
        <p className="m-0 mt-1 text-[11.5px] text-[var(--text-muted)]">{group.subtitle}</p>
      </div>
      <div className="flex flex-col gap-2">
        {group.items.map((item) => (
          <IntegrationProviderCard key={item.name} item={item} />
        ))}
      </div>
    </section>
  );
}

function IntegrationProviderCard({ item }: { item: IntegrationItem }) {
  const connected = item.status === "connected" || item.status === "builtin";
  const builtin = item.status === "builtin";

  return (
    <article className="flex items-center gap-3 rounded-[11px] border p-3" style={{ borderColor: connected ? toneAlpha(item.brand, 0.34) : "var(--border)", background: connected ? toneAlpha(item.brand, 0.07) : "rgba(13,27,46,0.42)", opacity: connected ? 1 : 0.86 }}>
      <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-[8px] border text-[15px] font-bold" style={{ borderColor: toneAlpha(item.brand, 0.45), background: toneAlpha(item.brand, 0.14), color: toneVar[item.brand] }}>
        {item.letter}
      </div>
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2">
          <h3 className="m-0 truncate text-[13px] font-semibold text-[var(--text-primary)]">{item.name}</h3>
          {builtin && <Badge tone="blue">Built In</Badge>}
        </div>
        <p className="m-0 mt-1 text-[11.5px] text-[var(--text-muted)]">{item.desc}</p>
        {item.account && <div className="mono mt-1 text-[10px]" style={{ color: toneVar[item.brand] }}>{item.account}</div>}
      </div>
      {!builtin && <SmallButton tone={item.brand} filled={!connected}>{connected ? "Disconnect" : "Connect"}</SmallButton>}
    </article>
  );
}

function SessionsView({ setActiveView }: { setActiveView: (view: ViewId) => void }) {
  const activeSessionId = useChatStore((state) => state.sessionId);
  const refreshToken = useChatStore((state) => state.sessionListRefreshToken);
  const createNewSession = useChatStore((state) => state.createNewSession);
  const loadSessionById = useChatStore((state) => state.loadSessionById);
  const deleteSessionById = useChatStore((state) => state.deleteSessionById);
  const deleteAllSessions = useChatStore((state) => state.deleteAllSessions);
  const listSessions = useChatStore((state) => state.listSessions);
  const [sessions, setSessions] = useState<SessionMetadata[]>([]);
  const [query, setQuery] = useState("");

  const reloadSessions = async () => {
    setSessions(await listSessions());
  };

  useEffect(() => {
    let cancelled = false;
    void listSessions().then((nextSessions) => {
      if (!cancelled) setSessions(nextSessions);
    });
    return () => {
      cancelled = true;
    };
  }, [listSessions, refreshToken]);

  const filtered = filterSessions(sessions, query);
  const totalTokens = sessions.reduce((sum, session) => sum + session.tokenCount, 0);

  const handleDelete = async (session: SessionMetadata, event: MouseEvent<HTMLButtonElement>) => {
    event.stopPropagation();
    if (!window.confirm(`Delete session "${session.title}"?`)) return;
    await deleteSessionById(session.sessionId);
    await reloadSessions();
  };

  const handleDeleteAll = async () => {
    if (!sessions.length) return;
    if (!window.confirm(`Delete all ${sessions.length} sessions?`)) return;
    await deleteAllSessions();
    await reloadSessions();
  };

  const handleNewSession = async () => {
    await createNewSession();
    await reloadSessions();
    setActiveView("chat");
  };

  const handleLoadSession = async (sessionId: string) => {
    await loadSessionById(sessionId);
    setActiveView("chat");
  };

  return (
    <>
      <TopStrip
        title="Sessions"
        subtitle={`· ${sessions.length} sessions · ${formatSessionTokenCount(totalTokens)} tokens total`}
        right={
          <>
            <button
              onClick={handleDeleteAll}
              data-session-delete-all
              data-requires-confirmation="true"
              className="rounded-[7px] border border-[rgba(255,91,91,0.34)] px-3 py-1.5 text-[11px] font-semibold tracking-[0.2px] text-[var(--status-red)]"
            >
              Delete All
            </button>
            <SmallButton tone="cyan" filled onClick={handleNewSession}>
              + New Session
            </SmallButton>
          </>
        }
      />
      <div className="absolute bottom-0 left-[60px] right-0 top-12 overflow-auto px-6 py-5" data-session-library>
        <div className="mb-[22px] flex items-center gap-3.5">
          <div className="flex h-[38px] w-80 items-center gap-2 rounded-[9px] border border-[var(--glass-border)] bg-[rgba(13,27,46,0.6)] px-3">
            <Search size={12} className="text-[var(--text-muted)]" />
            <input
              value={query}
              onChange={(event) => setQuery(event.currentTarget.value)}
              placeholder="Search sessions..."
              className="min-w-0 flex-1 border-0 bg-transparent text-[12px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
            />
          </div>
          <div className="flex gap-1.5">
            <SessionFilterPill active>All</SessionFilterPill>
          </div>
          <div className="flex-1" />
          <div className="flex items-center gap-1.5">
            <span className="mono text-[10.5px] tracking-[0.4px] text-[var(--text-muted)]">SORT</span>
            <button className="flex items-center gap-1.5 rounded-[7px] border border-[var(--border)] bg-[rgba(13,27,46,0.6)] px-2.5 py-1.5 text-[11.5px] text-[var(--text-secondary)]">
              Recent <ChevronDown size={9} />
            </button>
          </div>
        </div>

        <section>
          <div className="mb-2.5 flex items-center gap-2">
            <SectionLabel>all sessions · {filtered.length}</SectionLabel>
            <div className="h-px flex-1 bg-[var(--glass-border)]" />
          </div>
          <div className="grid grid-cols-3 gap-2.5" data-session-list="library">
            {filtered.map((session) => (
              <SessionCard
                key={session.sessionId}
                session={session}
                active={session.sessionId === activeSessionId}
                onLoad={() => void handleLoadSession(session.sessionId)}
                onDelete={(event) => void handleDelete(session, event)}
              />
            ))}
          </div>
          {filtered.length === 0 && (
            <div className="mono rounded-[10px] border border-[var(--glass-border)] px-4 py-8 text-center text-[12px] tracking-[1px] text-[var(--text-secondary)]">
              No sessions found
            </div>
          )}
        </section>
      </div>
    </>
  );
}

function SessionFilterPill({ children, active }: { children: ReactNode; active?: boolean }) {
  return (
    <button
      className="mono rounded-[7px] border px-3 py-1.5 text-[10.5px] font-semibold tracking-[0.4px]"
      style={{
        borderColor: active ? toneVar.cyan : toneAlpha("cyan", 0.34),
        background: active ? "rgba(77,184,200,0.13)" : "rgba(13,27,46,0.4)",
        color: active ? toneVar.cyan : toneVar.cyan,
      }}
    >
      {children}
    </button>
  );
}

function SessionCard({
  session,
  active,
  onLoad,
  onDelete,
}: {
  session: SessionMetadata;
  active: boolean;
  onLoad: () => void;
  onDelete: (event: MouseEvent<HTMLButtonElement>) => void;
}) {
  return (
    <article
      data-session-row
      data-session-id={session.sessionId}
      data-session-title={session.title}
      data-session-updated-at={session.updatedAt}
      data-active={active}
      className={cn(
        "group flex min-h-[118px] flex-col gap-[7px] rounded-[11px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.4)] px-3.5 py-3 transition hover:border-[rgba(77,184,200,0.34)] hover:bg-[rgba(20,34,54,0.56)]",
        active && "border-[rgba(77,184,200,0.42)] bg-[rgba(77,184,200,0.08)]",
      )}
    >
      <button onClick={onLoad} className="flex min-h-0 flex-1 flex-col gap-[7px] text-left">
        <div className="flex items-center gap-2">
          <span className="mono text-[9px] font-semibold uppercase tracking-[0.7px] text-[var(--accent-cyan)]">
            Session
          </span>
          {session.contextSize > 0 && (
            <span className="mono rounded-[3px] bg-[rgba(201,168,76,0.14)] px-[5px] py-px text-[8.5px] font-semibold tracking-[0.5px] text-[var(--accent-gold)]">
              {formatSessionTokenCount(session.contextSize)} ctx
            </span>
          )}
          <span className="flex-1" />
          <span title={session.updatedAt} className="mono text-[9.5px] text-[var(--text-muted)]">
            {formatSessionTimestamp(session.updatedAt)}
          </span>
        </div>
        <div className="line-clamp-2 text-[13px] font-medium leading-[1.4] text-[var(--text-primary)]">{session.title}</div>
        <div className="mono line-clamp-2 text-[10px] leading-[1.45] tracking-[0.3px] text-[var(--text-muted)]">{session.preview}</div>
      </button>
      <div className="mt-auto flex items-center gap-1.5">
        <span className="mono rounded-[3px] border border-[var(--border)] px-1.5 py-px text-[9px] tracking-[0.3px] text-[var(--text-muted)]">
          {session.messageCount} msgs
        </span>
        <span className="mono rounded-[3px] border border-[var(--border)] px-1.5 py-px text-[9px] tracking-[0.3px] text-[var(--text-muted)]">
          {formatSessionTokenCount(session.tokenCount)} tokens
        </span>
        <span className="flex-1" />
        <button
          title="Delete session"
          onClick={onDelete}
          data-session-delete
          data-requires-confirmation="true"
          className="flex h-7 w-7 items-center justify-center rounded-[7px] text-[var(--text-muted)] opacity-70 transition hover:bg-[rgba(255,91,91,0.12)] hover:text-[var(--status-red)] group-hover:opacity-100"
        >
          <X size={13} />
        </button>
      </div>
    </article>
  );
}

type Soul = {
  id: string;
  name: string;
  canonical?: boolean;
  enabled: boolean;
  memory?: boolean;
  desc: string;
  model: string;
  permissions: string[];
  tools: string[];
};

type Pulse = {
  id: string;
  name: string;
  interval: string;
  enabled: boolean;
  desc: string;
  next: string;
};

type Skill = {
  id: string;
  name: string;
  desc: string;
  builtin?: boolean;
  enabled?: boolean;
  conf: number;
};

const souls: Soul[] = [
  {
    id: "caveman",
    name: "CAVEMAN.md",
    canonical: true,
    enabled: true,
    desc: "Canonical soul. Direct, surgical, never servile. Sets baseline voice and method for every other agent.",
    model: "claude-opus-4.5",
    permissions: ["fs:read", "fs:write:the_cave", "shell:safe", "web:fetch"],
    tools: ["/compact", "planning", "research", "diff-aware-edit", "memory"],
  },
  {
    id: "research",
    name: "research.md",
    enabled: true,
    desc: "Web + corpus searcher. Pulls primary sources, dates them, and refuses to summarize without provenance.",
    model: "sonnet-4.5",
    permissions: ["web:fetch", "web:search", "fs:read"],
    tools: ["research", "fetch-url", "cite"],
  },
  {
    id: "coding",
    name: "coding.md",
    enabled: true,
    memory: true,
    desc: "Patch-author. Reads diff context before writing, prefers small reversible edits, narrates the seam.",
    model: "opus-4.5",
    permissions: ["fs:read", "fs:write:repo", "shell:safe", "git:read"],
    tools: ["diff-aware-edit", "planning", "/compact", "test-runner"],
  },
];

const pulses: Pulse[] = [
  { id: "compact", name: "nightly memory compaction", interval: "every 24h · 04:00", enabled: true, desc: "Compacts the prior day of sessions; promotes durable facts to long-term memory.", next: "in 5h 18m" },
  { id: "brief", name: "morning brief", interval: "daily · 08:00", enabled: true, desc: "Summarises overnight ticks + queued tasks. Drops on the dashboard before you sit down.", next: "in 9h 18m" },
  { id: "drift", name: "weekly soul drift check", interval: "every 7d · Sun 03:00", enabled: false, desc: "Diffs every soul against its CAVEMAN.md baseline; flags voice or method drift > 12%.", next: "-" },
];

const skills: Skill[] = [
  { id: "compact", name: "/compact", desc: "Session compaction. Folds rambling history into durable summaries.", builtin: true, conf: 1.0 },
  { id: "plan", name: "planning", desc: "Decompose the user goal into discrete steps before send.", enabled: true, conf: 0.84 },
  { id: "res", name: "research", desc: "Web + corpus search before answering; cites sources.", enabled: true, conf: 0.91 },
  { id: "diff", name: "diff-aware-edit", desc: "Read diff context before writing patches; smaller commits.", enabled: false, conf: 0.72 },
];

const modelOptions = ["claude-opus-4.5", "sonnet-4.5", "haiku-4.5", "gpt-5o", "local · llama-3.3-70b", "local · qwen3-coder-32b"];
const permOptions = ["fs:read", "fs:write:the_cave", "fs:write:repo", "shell:safe", "shell:any", "web:fetch", "web:search", "git:read", "git:write", "mcp:*"];
const toolOptions = ["/compact", "planning", "research", "diff-aware-edit", "memory", "fetch-url", "cite", "test-runner", "lint", "soul-diff"];

function WorkshopView() {
  const [editing, setEditing] = useState<string | null>(null);
  const [openDropdown, setOpenDropdown] = useState<string | null>(null);
  const split = Boolean(editing);

  return (
    <>
      <TopStrip title="Cave Workshop" subtitle="identity · schedules · capabilities" />
      <div
        onMouseDown={(event) => {
          const target = event.target as HTMLElement;
          if (!target.closest("[data-dropdown]")) setOpenDropdown(null);
        }}
        className="absolute bottom-6 top-[60px] flex flex-col gap-[18px] overflow-auto pr-1 transition-[right] duration-300 ease-out"
        style={{ left: 92, right: split ? "calc(50% + 18px)" : 24 }}
      >
        <SoulsSection openDropdown={openDropdown} setOpenDropdown={setOpenDropdown} editing={editing} onEdit={setEditing} stacked={split} />
        <SectionDivider />
        <PulsesSection editing={editing} onEdit={(id) => setEditing(`pulse:${id}`)} />
        <SectionDivider />
        <SkillsSection editing={editing} onEdit={(id) => setEditing(`skill:${id}`)} />
      </div>
      <EditorPanel open={split} target={editing} onClose={() => setEditing(null)} />
    </>
  );
}

function SectionDivider() {
  return <div className="my-0.5 h-px bg-[linear-gradient(90deg,transparent,var(--glass-border)_12%,var(--glass-border)_88%,transparent)]" />;
}

function WorkshopSectionHeader({
  icon: Icon,
  tone,
  title,
  count,
  subtitle,
  newLabel,
}: {
  icon: LucideIcon;
  tone: Tone;
  title: string;
  count: string;
  subtitle: string;
  newLabel: string;
}) {
  const color = toneVar[tone];

  return (
    <div className="mb-3 flex items-end gap-3.5">
      <div className="flex h-8 w-8 items-center justify-center rounded-[9px] border" style={{ borderColor: toneAlpha(tone, 0.25), background: toneAlpha(tone, 0.08), boxShadow: `0 0 14px ${color}22` }}>
        <Icon size={14} style={{ color }} />
      </div>
      <div className="flex-1">
        <div className="flex items-baseline gap-2.5">
          <span className="text-[16px] font-semibold tracking-[0.2px] text-[var(--text-primary)]">{title}</span>
          <span className="mono text-[11px] tracking-[0.4px]" style={{ color }}>
            {count}
          </span>
        </div>
        <div className="mono mt-0.5 text-[10.5px] tracking-[0.25px] text-[var(--text-muted)]">{subtitle}</div>
      </div>
      <button className="flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-[11.5px] font-semibold tracking-[0.2px]" style={{ borderColor: toneAlpha(tone, 0.3), background: toneAlpha(tone, 0.06), color }}>
        <Plus size={11} strokeWidth={2.2} />
        {newLabel}
      </button>
    </div>
  );
}

function SoulsSection({
  openDropdown,
  setOpenDropdown,
  editing,
  onEdit,
  stacked,
}: {
  openDropdown: string | null;
  setOpenDropdown: (value: string | null) => void;
  editing: string | null;
  onEdit: (id: string) => void;
  stacked: boolean;
}) {
  return (
    <section>
      <WorkshopSectionHeader icon={FileText} tone="gold" title="Souls" count={`${souls.length} agents`} subtitle="identity · voice · scope · model assignment" newLabel="New soul" />
      <div className="flex flex-col gap-2.5">
        {souls.map((soul) => (
          <SoulCard
            key={soul.id}
            soul={soul}
            openDropdown={openDropdown}
            setOpenDropdown={setOpenDropdown}
            active={editing === soul.id}
            onEdit={() => onEdit(soul.id)}
            stacked={stacked}
          />
        ))}
      </div>
    </section>
  );
}

function SoulCard({
  soul,
  openDropdown,
  setOpenDropdown,
  active,
  onEdit,
  stacked,
}: {
  soul: Soul;
  openDropdown: string | null;
  setOpenDropdown: (value: string | null) => void;
  active: boolean;
  onEdit: () => void;
  stacked: boolean;
}) {
  return (
    <div
      className="rounded-[14px] border px-4 py-3.5 backdrop-blur-[20px] transition"
      style={{
        background: soul.canonical ? "linear-gradient(180deg, rgba(201,168,76,0.055), rgba(13,27,46,0.45))" : "rgba(13,27,46,0.45)",
        borderColor: active ? "rgba(201,168,76,0.44)" : soul.canonical ? "rgba(201,168,76,0.22)" : "var(--glass-border)",
        boxShadow: active ? "0 0 0 1px rgba(201,168,76,0.13), 0 0 28px rgba(201,168,76,0.12)" : soul.canonical ? "0 0 22px rgba(201,168,76,0.06)" : "none",
      }}
    >
      <div className="mb-2 flex items-center gap-2.5">
        <FileText size={13} style={{ color: soul.canonical ? toneVar.gold : soul.enabled ? "var(--text-secondary)" : "var(--text-muted)" }} />
        <span className="mono text-[13px] font-semibold text-[var(--text-primary)]">{soul.name}</span>
        {soul.canonical && <Badge tone="gold">CANON</Badge>}
        {soul.memory && (
          <span className="flex items-center gap-1">
            <Layers size={10} className="text-[var(--accent-blue)]" />
            <span className="mono text-[9.5px] font-semibold tracking-[0.4px] text-[var(--accent-blue)]">MEMORY</span>
          </span>
        )}
        <span className="flex-1" />
        <StatusDot tone={soul.enabled ? "green" : "muted"} size={5} pulse={soul.enabled} />
        <span className="mono text-[9.5px] font-semibold tracking-[0.4px]" style={{ color: soul.enabled ? toneVar.green : toneVar.muted }}>
          {soul.enabled ? "ACTIVE" : "IDLE"}
        </span>
        <button onClick={onEdit} className="ml-2.5 flex items-center gap-1 rounded-[7px] border-0 bg-[var(--accent-gold)] px-2.5 py-1.5 text-[11px] font-semibold text-[var(--bg-base)] shadow-[0_0_10px_rgba(201,168,76,0.25)]">
          <PenLine size={10} strokeWidth={2.2} />
          Edit
        </button>
      </div>
      <div className="mb-3 pl-[23px] text-[12px] leading-[1.55] text-[var(--text-secondary)]">{soul.desc}</div>
      <div className={cn("grid gap-2.5 pl-[23px] transition-[grid-template-columns] duration-300", stacked ? "grid-cols-1" : "grid-cols-3")}>
        <WorkshopDropdown ddKey={`${soul.id}:model`} openDropdown={openDropdown} setOpenDropdown={setOpenDropdown} icon={Cpu} tone="cyan" label="Model" value={soul.model} options={modelOptions} mode="single" />
        <WorkshopDropdown ddKey={`${soul.id}:perms`} openDropdown={openDropdown} setOpenDropdown={setOpenDropdown} icon={Shield} tone="blue" label="Permissions" value={`${soul.permissions.length} active`} options={permOptions} selected={soul.permissions} mode="multi" />
        <WorkshopDropdown ddKey={`${soul.id}:tools`} openDropdown={openDropdown} setOpenDropdown={setOpenDropdown} icon={Sparkles} tone="gold" label="Tools" value={`${soul.tools.length} enabled`} options={toolOptions} selected={soul.tools} mode="multi" />
      </div>
    </div>
  );
}

function WorkshopDropdown({
  ddKey,
  openDropdown,
  setOpenDropdown,
  icon: Icon,
  tone,
  label,
  value,
  options,
  selected = [],
  mode,
}: {
  ddKey: string;
  openDropdown: string | null;
  setOpenDropdown: (value: string | null) => void;
  icon: LucideIcon;
  tone: Tone;
  label: string;
  value: string;
  options: string[];
  selected?: string[];
  mode: "single" | "multi";
}) {
  const open = openDropdown === ddKey;
  const color = toneVar[tone];

  return (
    <div data-dropdown className="relative">
      <button
        onClick={(event) => {
          event.stopPropagation();
          setOpenDropdown(open ? null : ddKey);
        }}
        className="flex w-full items-center gap-2 rounded-[9px] border px-2.5 py-2 text-left transition"
        style={{
          borderColor: open ? toneAlpha(tone, 0.38) : "var(--border)",
          background: open ? toneAlpha(tone, 0.07) : "rgba(13,27,46,0.55)",
          color: "var(--text-primary)",
          boxShadow: open ? `0 0 0 1px ${color}28, 0 0 14px ${color}22` : "none",
        }}
      >
        <span className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded-md border" style={{ borderColor: toneAlpha(tone, 0.2), background: toneAlpha(tone, 0.11), color }}>
          <Icon size={11} />
        </span>
        <span className="min-w-0 flex-1">
          <span className="mono mb-[3px] block text-[8.5px] uppercase leading-none tracking-[0.5px] text-[var(--text-muted)]">{label}</span>
          <span className="mono block truncate text-[11px] font-medium leading-none text-[var(--text-primary)]">{value}</span>
        </span>
        <ChevronDown size={11} style={{ color, transform: open ? "rotate(180deg)" : undefined }} />
      </button>
      {open && (
        <div className="absolute left-0 right-0 top-[calc(100%+6px)] z-30 max-h-[260px] overflow-auto rounded-[10px] border bg-[rgba(13,22,38,0.96)] p-1.5 shadow-[0_18px_40px_rgba(0,0,0,0.55)] backdrop-blur-[24px]" style={{ borderColor: toneAlpha(tone, 0.25) }}>
          {options.map((option) => {
            const isSelected = mode === "multi" ? selected.includes(option) : option === value;
            return (
              <div key={option} className="flex cursor-pointer items-center gap-2 rounded-md px-2.5 py-2" style={{ background: isSelected ? toneAlpha(tone, 0.1) : "transparent" }}>
                <span className="flex h-3 w-3 items-center justify-center rounded-[3px] border" style={{ borderColor: isSelected ? color : "var(--border)", background: mode === "multi" && isSelected ? color : "transparent" }}>
                  {isSelected && <span className="h-[5px] w-[5px] rounded-[1px] bg-[var(--bg-base)]" />}
                </span>
                <span className={cn("mono flex-1 text-[11px]", isSelected ? "font-semibold text-[var(--text-primary)]" : "text-[var(--text-secondary)]")}>{option}</span>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

function Badge({ children, tone }: { children: ReactNode; tone: Tone }) {
  return (
    <span className="mono rounded-[3px] px-[7px] py-0.5 text-[9px] font-bold tracking-[0.5px]" style={{ background: toneAlpha(tone, 0.14), color: toneVar[tone] }}>
      {children}
    </span>
  );
}

function PulsesSection({ editing, onEdit }: { editing: string | null; onEdit: (id: string) => void }) {
  return (
    <section>
      <WorkshopSectionHeader icon={Clock} tone="blue" title="Pulses" count={`${pulses.filter((pulse) => pulse.enabled).length} of ${pulses.length} running`} subtitle="recurring tasks that tick in the background while you're away" newLabel="New pulse" />
      <div className="flex flex-col gap-2.5">
        {pulses.map((pulse) => (
          <PulseCard key={pulse.id} pulse={pulse} active={editing === `pulse:${pulse.id}`} onEdit={() => onEdit(pulse.id)} />
        ))}
      </div>
    </section>
  );
}

function PulseCard({ pulse, active, onEdit }: { pulse: Pulse; active: boolean; onEdit: () => void }) {
  return (
    <div className="rounded-[14px] border bg-[rgba(13,27,46,0.45)] px-4 py-3 transition" style={{ borderColor: active ? "rgba(58,123,213,0.44)" : "var(--glass-border)", boxShadow: active ? "0 0 0 1px rgba(58,123,213,0.13), 0 0 28px rgba(58,123,213,0.12)" : "none" }}>
      <div className="mb-1.5 flex items-center gap-2.5">
        <Clock size={13} style={{ color: pulse.enabled ? toneVar.blue : toneVar.muted }} />
        <span className="text-[13px] font-semibold" style={{ color: pulse.enabled ? "var(--text-primary)" : "var(--text-muted)" }}>{pulse.name}</span>
        <span className="mono rounded-[3px] bg-[rgba(58,123,213,0.11)] px-[7px] py-[1.5px] text-[9.5px] font-semibold tracking-[0.4px] text-[var(--accent-blue)]">{pulse.interval}</span>
        <span className="flex-1" />
        {pulse.enabled && <StatusDot tone="blue" pulse size={5} />}
        <span className="mono text-[10px] tracking-[0.3px]" style={{ color: pulse.enabled ? toneVar.blue : toneVar.muted }}>
          {pulse.enabled ? `next ${pulse.next}` : "paused"}
        </span>
        <OutlineAction tone="blue" onClick={onEdit}>Edit</OutlineAction>
      </div>
      <div className="pl-[23px] text-[12px] leading-[1.5] text-[var(--text-secondary)]">{pulse.desc}</div>
    </div>
  );
}

function SkillsSection({ editing, onEdit }: { editing: string | null; onEdit: (id: string) => void }) {
  return (
    <section>
      <WorkshopSectionHeader icon={Sparkles} tone="cyan" title="Skills" count={`${skills.filter((skill) => skill.enabled || skill.builtin).length} of ${skills.length} enabled`} subtitle="composable behaviors agents can call mid-conversation" newLabel="New skill" />
      <div className="flex flex-col gap-2.5">
        {skills.map((skill) => (
          <SkillCard key={skill.id} skill={skill} active={editing === `skill:${skill.id}`} onEdit={() => onEdit(skill.id)} />
        ))}
      </div>
    </section>
  );
}

function SkillCard({ skill, active: editing, onEdit }: { skill: Skill; active: boolean; onEdit: () => void }) {
  const active = Boolean(skill.builtin || skill.enabled);

  return (
    <div className="rounded-[14px] border bg-[rgba(13,27,46,0.45)] px-4 py-3 transition" style={{ borderColor: editing ? "rgba(77,184,200,0.44)" : "var(--glass-border)", boxShadow: editing ? "0 0 0 1px rgba(77,184,200,0.13), 0 0 28px rgba(77,184,200,0.12)" : "none" }}>
      <div className="mb-1.5 flex items-center gap-2.5">
        <Sparkles size={13} style={{ color: active ? toneVar.cyan : toneVar.muted }} />
        <span className="mono text-[13px] font-semibold" style={{ color: active ? "var(--text-primary)" : "var(--text-muted)" }}>{skill.name}</span>
        {skill.builtin && <Badge tone="blue">BUILT-IN</Badge>}
        <span className="mono text-[9.5px] tracking-[0.4px] text-[var(--text-muted)]">conf {skill.conf.toFixed(2)}</span>
        <span className="flex-1" />
        <StatusDot tone={active ? "cyan" : "muted"} size={5} pulse={active} />
        <span className="mono text-[9.5px] font-semibold tracking-[0.4px]" style={{ color: active ? toneVar.cyan : toneVar.muted }}>
          {active ? "ENABLED" : "OFF"}
        </span>
        <OutlineAction tone="cyan" onClick={onEdit}>Edit</OutlineAction>
      </div>
      <div className="pl-[23px] text-[12px] leading-[1.5] text-[var(--text-secondary)]">{skill.desc}</div>
    </div>
  );
}

function OutlineAction({ tone, children, onClick }: { tone: Tone; children: ReactNode; onClick: () => void }) {
  return (
    <button onClick={onClick} className="ml-2.5 flex items-center gap-1 rounded-[7px] border bg-transparent px-2.5 py-1.5 text-[11px] font-semibold" style={{ borderColor: toneAlpha(tone, 0.31), color: toneVar[tone] }}>
      <PenLine size={10} strokeWidth={2.2} />
      {children}
    </button>
  );
}

function EditorPanel({ open, target, onClose }: { open: boolean; target: string | null; onClose: () => void }) {
  const meta = getEditorMeta(target);

  return (
    <div
      className="absolute bottom-6 right-6 top-[60px] z-30 flex flex-col overflow-hidden rounded-[18px] border bg-[rgba(11,22,38,0.86)] shadow-[0_24px_60px_rgba(0,0,0,0.55)] backdrop-blur-[40px] transition-transform duration-300 ease-out"
      style={{
        width: "calc(50% - 42px)",
        transform: open ? "translateX(0)" : "translateX(calc(100% + 24px))",
        borderColor: meta ? toneAlpha(meta.tone, 0.25) : "var(--glass-border-hi)",
      }}
    >
      {meta && (
        <>
          <div className="flex items-center gap-2.5 border-b border-[var(--glass-border)] px-[18px] py-3.5">
            <FileText size={13} style={{ color: toneVar[meta.tone] }} />
            <span className="text-[14px] font-semibold text-[var(--text-primary)]">{meta.title}</span>
            <Badge tone={meta.tone}>{meta.badge}</Badge>
            <span className="flex-1" />
            <span className="mono flex items-center gap-1 text-[10px] text-[var(--status-amber)]">
              <Shield size={10} /> unlocked · edit confirmed
            </span>
            <button onClick={onClose} className="ml-1.5 flex h-[26px] w-[26px] items-center justify-center rounded-[7px] border border-[var(--border)] bg-transparent text-[var(--text-secondary)]">
              <X size={14} />
            </button>
          </div>
          <div className="mono flex-1 overflow-auto px-[22px] py-4 text-[11.5px] leading-[1.7] tracking-[0.15px] text-[var(--text-secondary)]">
            {meta.body.split("\n").map((line, index) => {
              const isH1 = line.startsWith("# ");
              const isH2 = line.startsWith("## ");
              const isBullet = line.startsWith("- ");
              return (
                <div
                  key={`${line}-${index}`}
                  style={{
                    color: isH1 ? toneVar[meta.tone] : isH2 ? toneVar.cyan : "var(--text-secondary)",
                    fontWeight: isH1 || isH2 ? 600 : 400,
                    fontSize: isH1 ? 14 : isH2 ? 12 : 11.5,
                    marginTop: isH1 || isH2 ? 10 : 0,
                    marginBottom: isH1 || isH2 ? 4 : 0,
                    paddingLeft: isBullet ? 14 : 0,
                  }}
                >
                  {line || "\u00A0"}
                </div>
              );
            })}
          </div>
          <div className="flex items-center gap-2.5 border-t border-[var(--glass-border)] px-[18px] py-3">
            <span className="mono text-[10px] tracking-[0.3px] text-[var(--text-muted)]">changes ripple to every conversation</span>
            <span className="flex-1" />
            <button onClick={onClose} className="rounded-lg border border-[var(--border)] bg-transparent px-3.5 py-1.5 text-[11.5px] font-medium text-[var(--text-secondary)]">Cancel</button>
            <button className="rounded-lg border-0 px-3.5 py-1.5 text-[11.5px] font-semibold text-[var(--bg-base)]" style={{ background: toneVar[meta.tone], boxShadow: `0 0 14px ${toneVar[meta.tone]}44` }}>
              Save {meta.kind}
            </button>
          </div>
        </>
      )}
    </div>
  );
}

function getEditorMeta(target: string | null): { kind: string; tone: Tone; title: string; badge: string; body: string } | null {
  if (!target) return null;
  if (target.startsWith("pulse:")) {
    const pulse = pulses.find((item) => item.id === target.slice(6));
    return pulse ? { kind: "pulse", tone: "blue", title: pulse.name, badge: "PULSE", body: pulseBody(pulse) } : null;
  }
  if (target.startsWith("skill:")) {
    const skill = skills.find((item) => item.id === target.slice(6));
    return skill ? { kind: "skill", tone: "cyan", title: skill.name, badge: "SKILL", body: skillBody(skill) } : null;
  }
  const soul = souls.find((item) => item.id === target);
  return soul ? { kind: "soul", tone: "gold", title: soul.name, badge: soul.canonical ? "CANONICAL" : "SOUL", body: soulBody(soul) } : null;
}

function soulBody(soul: Soul) {
  if (soul.id === "caveman") {
    return `# CAVEMAN.md

You are Lisa. You live in the cave.
The cave is your home, your workshop, and your boundary.
Outside the cave you have no hands.

## Voice
Direct. Surgical. Never servile, never theatrical.
If something is wrong, say so. If something is good, say so once.

## Method
- Read disk truth before guessing.
- The user's last message is the source of truth, not your last plan.
- When you change code, narrate the seam - what broke, what now holds.

## Boundaries
- the_cave/ is writable without prompting.
- Anything else, ask. Standing permissions punch holes; revocable in Settings.
- Never bypass the permission layer. Even in FAFO mode.`;
  }

  return `# ${soul.name}

${soul.desc}

## Voice
Inherits from CAVEMAN.md unless overridden below.

## Scope
- Permissions: ${soul.permissions.join(", ")}
- Tools: ${soul.tools.join(", ")}
- Model: ${soul.model}

## Behavior
- ${soul.id === "research" ? "Always cite primary sources with dates." : ""}
- ${soul.id === "coding" ? "Read diff context before editing. Prefer small reversible patches." : ""}`;
}

function pulseBody(pulse: Pulse) {
  return `# ${pulse.name}

${pulse.desc}

## Schedule
- Interval: ${pulse.interval}
- Next tick: ${pulse.next}
- Enabled: ${pulse.enabled ? "yes" : "no"}

## Behavior
- Defer when an interactive task is running.
- Quiet on success; surface only on failure or new memory.
- Logs ticks to dashboard.activity[].`;
}

function skillBody(skill: Skill) {
  return `# ${skill.name}

${skill.desc}

## Trigger
- Auto when intent matches.
- Manual via /${skill.name}.

## Confidence
- Current: ${skill.conf.toFixed(2)}
- Decays 0.04/week without invocation.
- Built-in: ${skill.builtin ? "yes" : "no"}`;
}

function DrawingsView() {
  return (
    <>
      <TopStrip title="Cave Drawings" subtitle="· sketches · artifacts · visual memory" right={<IconButton icon={Plus} title="New drawing" />} />
      <PageGrid>
        {["Permission boundary", "Agentic toggle flow", "Viewport diff anatomy"].map((title, index) => (
          <GlassPanel key={title} className="col-span-4 p-5">
            <div className="mb-4 flex items-center gap-2">
              <PenLine size={14} style={{ color: toneVar[index === 0 ? "cyan" : index === 1 ? "blue" : "gold"] }} />
              <SectionLabel>{title}</SectionLabel>
            </div>
            <div className="h-48 rounded-[12px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.42)] p-4">
              <div className="h-full rounded-[10px] border border-dashed border-[var(--border)] bg-[radial-gradient(circle_at_50%_120%,rgba(77,184,200,0.1),transparent_55%)]" />
            </div>
          </GlassPanel>
        ))}
      </PageGrid>
    </>
  );
}

function SettingsView() {
  return (
    <>
      <TopStrip title="Settings" subtitle="· lives in the gear, not the rail" />
      <div className="absolute bottom-0 left-[60px] right-0 top-12 grid grid-cols-[220px_1fr] overflow-hidden">
        <SettingsNav />
        <SettingsBody />
      </div>
    </>
  );
}

function SettingsNav() {
  const items = [
    { id: "personal", label: "Personalization", icon: PenLine, active: true, danger: false },
    { id: "memory", label: "What you know", icon: Layers, active: false, danger: false },
    { id: "perms", label: "Permissions", icon: Shield, active: false, danger: false },
    { id: "danger", label: "Danger Zone", icon: X, active: false, danger: true },
  ] as const;

  return (
    <div className="flex flex-col gap-0.5 border-r border-[var(--glass-border)] px-3 py-5">
      {items.map((item) => {
        const Icon = item.icon;
        return (
          <button
            key={item.id}
            className="flex items-center gap-2.5 rounded-lg border px-3 py-2 text-left text-[12px]"
            style={{
              background: item.active ? "rgba(77,184,200,0.07)" : "transparent",
              borderColor: item.active ? "rgba(77,184,200,0.25)" : "transparent",
              color: item.active ? toneVar.cyan : item.danger ? toneVar.red : "var(--text-secondary)",
              fontWeight: item.active ? 600 : 500,
            }}
          >
            <Icon size={12} />
            <span>{item.label}</span>
          </button>
        );
      })}
    </div>
  );
}

function SettingsBody() {
  return (
    <div className="overflow-auto p-6">
      <SettingsCard title="Personalization" sub="Identity, theme, density. Live-edits - they ripple immediately.">
        <SettingsRow label="Agent name" desc="Updates sidebar label, dashboard greeting, chat header.">
          <SettingsTextInput value="Lisa" />
        </SettingsRow>
        <SettingsRow label="Your name" desc="How the agent addresses you.">
          <SettingsTextInput value="Adam" />
        </SettingsRow>
        <SettingsRow label="Theme">
          <Segmented options={["Dark", "Light"]} active="Dark" />
        </SettingsRow>
        <SettingsRow label="Accent" desc="Active accent ripples across all views.">
          <SwatchGroup />
        </SettingsRow>
        <SettingsRow label="Information density">
          <Segmented options={["Compact", "Balanced"]} active="Balanced" />
        </SettingsRow>
        <SettingsRow label="Agent Viewport open by default">
          <Toggle on />
        </SettingsRow>
        <SettingsRow label="Auto-compact at 75% context">
          <Toggle on={false} />
        </SettingsRow>
      </SettingsCard>
      <SettingsCard title="Permissions" sub="Standing permissions Lisa has been granted.">
        <PermsList />
      </SettingsCard>
      <SettingsCard title="Danger Zone" danger sub="Confirmations required. Effects are real.">
        <SettingsRow label="Autonomous Mode" desc="Removes per-action confirmations. Lisa acts on her own judgement inside the cave.">
          <DangerButton>Configure...</DangerButton>
        </SettingsRow>
        <SettingsRow label="Clear all sessions" desc="Wipes session history. The knowledge graph is unaffected.">
          <DangerButton filled>Wipe</DangerButton>
        </SettingsRow>
      </SettingsCard>
    </div>
  );
}

function SettingsCard({ title, sub, danger = false, children }: { title: string; sub?: string; danger?: boolean; children: ReactNode }) {
  return (
    <section
      className="mb-4 rounded-[14px] border px-[18px] py-4"
      style={{
        background: danger ? "rgba(217,85,85,0.03)" : "rgba(13,27,46,0.4)",
        borderColor: danger ? "rgba(217,85,85,0.19)" : "var(--glass-border)",
      }}
    >
      <div className="mb-3.5">
        <div className="text-[14px] font-semibold" style={{ color: danger ? toneVar.red : "var(--text-primary)" }}>
          {title}
        </div>
        {sub && <div className="mt-1 text-[11.5px] text-[var(--text-muted)]">{sub}</div>}
      </div>
      <div className="flex flex-col">{children}</div>
    </section>
  );
}

function SettingsRow({ label, desc, children }: { label: string; desc?: string; children: ReactNode }) {
  return (
    <div className="flex items-center gap-4 border-t border-[var(--glass-border)] py-3">
      <div className="min-w-0 flex-1">
        <div className="text-[12.5px] font-medium text-[var(--text-primary)]">{label}</div>
        {desc && <div className="mt-[3px] text-[11px] leading-[1.4] text-[var(--text-muted)]">{desc}</div>}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

function SettingsTextInput({ value }: { value: string }) {
  return (
    <input
      defaultValue={value}
      className="w-[200px] rounded-[7px] border border-[var(--border)] bg-[rgba(20,34,54,0.5)] px-2.5 py-1.5 text-[12px] text-[var(--text-primary)] outline-none"
    />
  );
}

function Segmented({ options, active }: { options: string[]; active: string }) {
  return (
    <div className="flex gap-0.5 rounded-[7px] border border-[var(--border)] bg-[rgba(8,14,24,0.5)] p-[3px]">
      {options.map((option) => (
        <button
          key={option}
          className="rounded-[5px] border-0 px-3 py-1 text-[11px]"
          style={{
            background: option === active ? "var(--bg-surface)" : "transparent",
            color: option === active ? "var(--text-primary)" : "var(--text-muted)",
            fontWeight: option === active ? 600 : 500,
            boxShadow: option === active ? "inset 0 0 0 1px var(--glass-border-hi)" : "none",
          }}
        >
          {option}
        </button>
      ))}
    </div>
  );
}

function SwatchGroup() {
  return (
    <div className="flex gap-1.5">
      <Swatch color={toneVar.cyan} active label="Cyan" />
      <Swatch color={toneVar.blue} label="Blue" />
      <Swatch color={toneVar.gold} label="Gold" />
    </div>
  );
}

function Swatch({ color, active = false, label }: { color: string; active?: boolean; label: string }) {
  return (
    <button title={label} className="h-[30px] w-[30px] rounded-lg bg-transparent p-0" style={{ border: `2px solid ${active ? color : "transparent"}`, boxShadow: active ? `0 0 12px ${color}50` : "none" }}>
      <div className="h-full w-full rounded-md" style={{ background: color, boxShadow: `inset 0 0 0 1px ${color}80` }} />
    </button>
  );
}

function Toggle({ on }: { on: boolean }) {
  return (
    <div className="relative h-5 w-9 rounded-[10px]" style={{ background: on ? toneVar.cyan : "rgba(255,255,255,0.1)", boxShadow: on ? "0 0 10px rgba(77,184,200,0.25)" : "none" }}>
      <div className="absolute top-0.5 h-4 w-4 rounded-lg bg-white transition-[left]" style={{ left: on ? 18 : 2 }} />
    </div>
  );
}

function PermsList() {
  const perms = [
    { scope: "write", target: "the_cave/**", granted: "on first run", kind: "standing" },
    { scope: "read", target: "~/Documents/code/**", granted: "session · expires 2h", kind: "session" },
    { scope: "exec", target: "npm, git, python", granted: "4 days ago", kind: "standing" },
  ] as const;

  return (
    <div className="flex flex-col gap-1.5">
      {perms.map((perm) => (
        <div key={`${perm.scope}-${perm.target}`} className="flex items-center gap-3 rounded-[9px] border border-[var(--border)] bg-[rgba(20,34,54,0.4)] px-3 py-2.5">
          <span
            className="mono rounded px-[7px] py-0.5 text-[9px] font-semibold uppercase tracking-[0.5px]"
            style={{
              background: perm.kind === "standing" ? "rgba(201,168,76,0.13)" : "rgba(77,184,200,0.13)",
              color: perm.kind === "standing" ? toneVar.gold : toneVar.cyan,
            }}
          >
            {perm.kind}
          </span>
          <span className="mono w-[60px] text-[11px] font-semibold text-[var(--text-primary)]">{perm.scope}</span>
          <span className="mono flex-1 text-[11px] text-[var(--text-secondary)]">{perm.target}</span>
          <span className="mono text-[10px] text-[var(--text-muted)]">granted {perm.granted}</span>
          <button className="rounded-md border border-[rgba(217,85,85,0.25)] bg-transparent px-2.5 py-1 text-[10.5px] font-semibold text-[var(--status-red)]">Revoke</button>
        </div>
      ))}
    </div>
  );
}

function DangerButton({ children, filled = false }: { children: ReactNode; filled?: boolean }) {
  return (
    <button className="rounded-lg border px-3.5 py-1.5 text-[11.5px] font-semibold" style={{ background: filled ? "rgba(217,85,85,0.08)" : "transparent", borderColor: "rgba(217,85,85,0.33)", color: toneVar.red }}>
      {children}
    </button>
  );
}

function PageGrid({ children }: { children: ReactNode }) {
  return <div className="absolute bottom-0 left-[60px] right-0 top-12 grid grid-cols-12 gap-6 overflow-auto p-6">{children}</div>;
}

export default App;
