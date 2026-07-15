import { describe, expect, test } from "bun:test";
import {
  dispatchSlashCommand,
  slashHelpText,
  SLASH_COMMANDS,
  type SlashCommandContext,
  type SlashRuntimeEvent,
} from "../src/lib/slashCommands";

function makeContext(overrides: Partial<SlashCommandContext> = {}) {
  const calls: string[] = [];
  const messages: string[] = [];
  const events: SlashRuntimeEvent[] = [];
  const context: SlashCommandContext = {
    transport: "desktop",
    sessionId: "session-1",
    operatorId: "desktop",
    bridgeAuthorized: true,
    startNewSession: async () => {
      calls.push("new");
    },
    openModelCenter: () => {
      calls.push("model");
    },
    interrupt: async () => false,
    steer: async () => false,
    insertAssistantMessage: (content) => {
      messages.push(content);
      return "msg";
    },
    runCompact: async () => ({ compactFired: true, directive: "", timestamp: "" }) as never,
    getSessionGoal: () => null,
    setSessionGoal: async (goal) => {
      calls.push(`goal:${goal ?? ""}`);
    },
    listSkills: async () => [],
    readSkill: async () => ({ id: "", name: "", content: "" }),
    sendSkill: async () => {
      calls.push("skill");
    },
    createLoop: async () => ({ ok: true }),
    listLoops: async () => [],
    stopLoop: async () => ({ ok: true }),
    armPlanFirst: () => {
      calls.push("plan");
    },
    getPendingPermissions: () => [],
    respondToPermission: async (requestId, decision, contextNote) => {
      calls.push(`permission:${requestId}:${decision}:${contextNote ?? ""}`);
    },
    getPermissionMode: () => "ask",
    setPermissionMode: async (mode) => {
      calls.push(`mode:${mode}`);
    },
    getAgentName: () => "Code Dweller",
    emitRuntimeEvent: (event) => {
      events.push(event);
    },
    ...overrides,
  };
  return { context, calls, messages, events };
}

describe("shared slash catalog", () => {
  test("registered commands carry complete metadata", () => {
    for (const command of SLASH_COMMANDS) {
      expect(command.metadata.id).toBeTruthy();
      expect(command.metadata.argumentShape).toBeTruthy();
      expect(command.metadata.transports.length).toBeGreaterThan(0);
      expect(command.metadata.sideEffectClass).toBeTruthy();
      expect(command.metadata.modelTurn).toBeTruthy();
      expect(command.metadata.sessionScope).toBeTruthy();
      expect(command.metadata.authRequirement).toBeTruthy();
      expect(command.metadata.uiRequirement).toBeTruthy();
      expect(command.metadata.replyShape).toBeTruthy();
    }
  });

  test("bridge help only lists bridge-allowed commands", () => {
    const help = slashHelpText("bridge");
    expect(help).toContain("**/accept-plan**");
    expect(help).toContain("**/fafo**");
    expect(help).toContain("**/mode**");
    expect(help).toContain("**/session**");
    expect(help).not.toContain("**/model**");
  });
});

describe("interaction mode slash command", () => {
  test("/mode reports the current interaction mode", async () => {
    const { context, messages } = makeContext({
      getInteractionMode: () => "agentic",
      setInteractionMode: async () => undefined,
    });
    await dispatchSlashCommand("/mode", context);
    expect(messages[0]).toContain("Current mode: Agentic Caveman");
  });

  test("/mode code-dweller normalizes and persists through the context", async () => {
    const modes: string[] = [];
    const { context, messages, events } = makeContext({
      getInteractionMode: () => "caveman",
      setInteractionMode: async (mode) => {
        modes.push(mode);
      },
    });
    await dispatchSlashCommand("/mode code-dweller", context);
    expect(modes).toEqual(["code"]);
    expect(messages[0]).toBe("Mode changed: Code Dweller");
    expect(events.some((event) => event.outcome === "interaction_mode_code")).toBe(true);
  });

  test("invalid interaction mode fails closed", async () => {
    const modes: string[] = [];
    const { context, messages } = makeContext({
      getInteractionMode: () => "caveman",
      setInteractionMode: async (mode) => {
        modes.push(mode);
      },
    });
    await dispatchSlashCommand("/mode turbo", context);
    expect(modes).toEqual([]);
    expect(messages[0]).toBe("Usage: /mode caveman | agentic | code");
  });
});

describe("bridge session slash command", () => {
  test("/session reports the current route", async () => {
    const { context, messages } = makeContext({
      transport: "bridge",
      getSessionRoute: () => ({
        ok: true,
        target: "bridge",
        sessionId: "bridge-session",
        title: "Telegram work",
      }),
      setSessionRoute: async () => ({ ok: true, target: "bridge", sessionId: "bridge-session" }),
    });
    await dispatchSlashCommand("/session", context);
    expect(messages[0]).toContain("private session “Telegram work”");
  });

  test("/session desktop attaches only through the route callback", async () => {
    const targets: string[] = [];
    const { context, messages } = makeContext({
      transport: "bridge",
      getSessionRoute: () => ({ ok: true, target: "bridge", sessionId: "bridge-session" }),
      setSessionRoute: async (target) => {
        targets.push(target);
        return { ok: true, target: "desktop", sessionId: "desktop-session", title: "AFK build" };
      },
    });
    await dispatchSlashCommand("/session desktop", context);
    expect(targets).toEqual(["desktop"]);
    expect(messages[0]).toBe("Attached to desktop session “AFK build”.");
  });
});

describe("bridge slash dispatch", () => {
  test("metadata-refused commands still produce a visible bridge reply", async () => {
    const { context, messages, events } = makeContext({ transport: "bridge" });
    const result = await dispatchSlashCommand("/model", context);
    expect(result.handled).toBe(true);
    expect(messages[0]).toContain("not available from messaging bridges");
    expect(events.some((event) => event.phase === "refused" && event.command === "model")).toBe(true);
  });

  test("unknown bridge slash commands are handled visibly instead of becoming model turns", async () => {
    const { context, messages } = makeContext({ transport: "bridge" });
    const result = await dispatchSlashCommand("/not-real", context);
    expect(result.handled).toBe(true);
    expect(messages[0]).toBe("Unknown slash command: /not-real");
  });
});

// SLASH-STAGE-001 / AGENTIC-PLAN-ENTRY-001 contracts: /skills answers with the
// list (it no longer erases the composer back to "/"), and the agentic
// planning skill is guarded so it only ever enters the real planning pipeline.
describe("skills slash commands", () => {
  const skillEntries = [
    { id: "agentic-planning-skill", name: "Agentic Planning Skill", description: "Structured execution plans", origin: "user" as const },
    { id: "release-notes", name: "Release Notes", description: "Draft release notes", origin: "user" as const },
    { id: "sandbox-idea", name: "Sandbox Idea", description: "Not promoted yet", origin: "sandbox" as const },
  ];

  test("/skills lists invocable skills on desktop instead of rewriting the composer", async () => {
    const { context, messages } = makeContext({ listSkills: async () => skillEntries });
    const result = await dispatchSlashCommand("/skills", context);
    expect(result.handled).toBe(true);
    expect(result.keepInput).toBe(false);
    expect(messages[0]).toContain("**Skills**");
    expect(messages[0]).toContain("/agentic-planning");
    expect(messages[0]).toContain("/release-notes");
    expect(messages[0]).not.toContain("sandbox-idea");
  });

  test("/skills <prefix> narrows the listing", async () => {
    const { context, messages } = makeContext({ listSkills: async () => skillEntries });
    await dispatchSlashCommand("/skills release", context);
    expect(messages[0]).toContain("/release-notes");
    expect(messages[0]).not.toContain("/agentic-planning");
  });

  test("/agentic-planning without a request explains usage instead of sending", async () => {
    const { context, calls, messages } = makeContext({
      listSkills: async () => skillEntries,
      getInteractionMode: () => "code",
    });
    await dispatchSlashCommand("/agentic-planning", context);
    expect(calls).not.toContain("skill");
    expect(messages[0]).toContain("/agentic-planning <request>");
  });

  test("/agentic-planning is refused in caveman mode with a pointer to /plan", async () => {
    const { context, calls, messages, events } = makeContext({
      listSkills: async () => skillEntries,
      getInteractionMode: () => "caveman",
    });
    await dispatchSlashCommand("/agentic-planning build the exporter", context);
    expect(calls).not.toContain("skill");
    expect(messages[0]).toContain("/plan");
    expect(events.some((event) => event.phase === "refused" && event.command === "agentic-planning-skill")).toBe(true);
  });

  test("/agentic-planning with a request in agentic mode reaches sendSkill", async () => {
    const sent: Array<{ id: string; args: string }> = [];
    const { context } = makeContext({
      listSkills: async () => skillEntries,
      readSkill: async (id) => ({ id, name: "Agentic Planning Skill", content: "# skill body" }),
      getInteractionMode: () => "agentic",
      sendSkill: async (skill, args) => {
        sent.push({ id: skill.id, args });
      },
    });
    await dispatchSlashCommand("/agentic-planning build the exporter", context);
    expect(sent).toEqual([{ id: "agentic-planning-skill", args: "build the exporter" }]);
  });
});

describe("plan slash commands", () => {
  test("/accept-plan uses the plan response path", async () => {
    let responded = "";
    const { context, messages } = makeContext({
      getPlanArtifact: () => ({ planId: "plan-1", status: "awaiting_acceptance" }),
      respondToPlan: async (decision) => {
        responded = decision;
        return true;
      },
    });
    await dispatchSlashCommand("/accept-plan", context);
    expect(responded).toBe("accept");
    expect(messages[0]).toBe("Plan accepted.");
  });

  test("/request-changes requires a note", async () => {
    const { context, messages } = makeContext({
      getPlanArtifact: () => ({ planId: "plan-1", status: "awaiting_acceptance" }),
    });
    await dispatchSlashCommand("/request-changes", context);
    expect(messages[0]).toBe("Note required");
  });

  test("/cancel-plan refuses non-awaiting plans with the exact failure", async () => {
    const { context, messages } = makeContext({
      getPlanArtifact: () => ({ planId: "plan-1", status: "accepted" }),
    });
    await dispatchSlashCommand("/cancel-plan", context);
    expect(messages[0]).toBe("Plan cannot be cancelled from its current state");
  });
});

describe("permission slash commands", () => {
  test("empty permission queue returns the exact failure", async () => {
    const { context, messages } = makeContext();
    await dispatchSlashCommand("/allow", context);
    expect(messages[0]).toBe("No pending permission request");
  });

  test("/allow-session targets the scoped queue head", async () => {
    const { context, calls, messages } = makeContext({
      getPendingPermissions: () => [{ requestId: "perm-1", sessionId: "session-1" }],
    });
    await dispatchSlashCommand("/allow-session", context);
    expect(calls).toContain("permission:perm-1:session:");
    expect(messages[0]).toBe("Permission request allowed for this session.");
  });

  test("multiple pending requests fail closed as ambiguous", async () => {
    const { context, messages } = makeContext({
      getPendingPermissions: () => [{ requestId: "a" }, { requestId: "b" }],
    });
    await dispatchSlashCommand("/deny because risky", context);
    expect(messages[0]).toBe("Ambiguous permission target");
  });
});

describe("FAFO slash commands", () => {
  test("/fafo confirm without a fresh warning is refused", async () => {
    const { context, messages } = makeContext({ sessionId: "fafo-no-intent" });
    await dispatchSlashCommand("/fafo confirm", context);
    expect(messages[0]).toBe("Run /fafo first, then /fafo confirm");
  });

  test("/fafo then /fafo confirm enables mode through the shared mode setter", async () => {
    const { context, calls, messages } = makeContext({ sessionId: "fafo-intent" });
    await dispatchSlashCommand("/fafo", context);
    expect(messages[0]).toContain("FAFO runs ordinary actions immediately");
    await dispatchSlashCommand("/fafo confirm", context);
    expect(calls).toContain("mode:fafo");
    expect(messages.at(-1)).toBe("FAFO enabled.");
  });

  test("already-enabled FAFO returns the exact failure", async () => {
    const { context, messages } = makeContext({
      sessionId: "already-fafo",
      getPermissionMode: () => "fafo",
    });
    await dispatchSlashCommand("/fafo", context);
    expect(messages[0]).toBe("Already in FAFO");
  });
});
