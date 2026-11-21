import { describe, expect, test } from "bun:test";
import {
  composerSlashSubmission,
  dispatchComposerSlashSubmission,
  dispatchSlashCommand,
  resolveSlashCommand,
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
    expect(help).not.toContain("**/session**");
    expect(help).not.toContain("**/new**");
    expect(help).not.toContain("**/model**");
  });
});

describe("Code Dweller issue submission slash command", () => {
  test("/publish-issue opens only the desktop review modal, never publishes directly", async () => {
    const calls: string[] = [];
    const { context } = makeContext({
      openIssueComposer: async () => { calls.push("open"); },
    });
    const result = await dispatchSlashCommand("/publish-issue", context);
    expect(result.handled).toBe(true);
    expect(result.keepInput).toBe(false);
    expect(calls).toEqual(["open"]);
  });

  test("bridge invocation does not open a desktop publisher", async () => {
    const calls: string[] = [];
    const { context } = makeContext({
      transport: "bridge",
      openIssueComposer: async () => { calls.push("open"); },
    });
    await dispatchSlashCommand("/publish-issue", context);
    expect(calls).toEqual([]);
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

describe("bridge session tags", () => {
  test("one send executes staged and inline commands in order and preserves the visible draft", async () => {
    const operations: unknown[] = [];
    const { context } = makeContext({
      connectBridgeSession: async (id) => { operations.push(id); },
    });
    const body = "How would live coaching work?\n\nI tested live vision.";
    const visible = `/whatsapp ${body}`;
    const submission = composerSlashSubmission(visible, ["telegram", "discord"].map((name) => ({
      token: `/${name}`, definition: resolveSlashCommand(name)!,
    })));
    const progress = { next: 0, forwarded: [] };
    const send = async (content: string, modelContent?: string) => { operations.push({ content, modelContent }); };
    expect(await dispatchComposerSlashSubmission(submission, context, progress, send, false)).toBe(true);
    expect(operations).toEqual(["telegram", "discord", "whatsapp", { content: visible, modelContent: body }]);
  });

  test("retrying a failed send does not repeat completed commands", async () => {
    const bound: string[] = [];
    const { context } = makeContext({ connectBridgeSession: async (id) => { bound.push(id); } });
    const submission = composerSlashSubmission("Hello\n\nSecond paragraph", [{
      token: "/telegram", definition: resolveSlashCommand("telegram")!,
    }]);
    const progress = { next: 0, forwarded: [] };
    await expect(dispatchComposerSlashSubmission(submission, context, progress, async () => {
      throw new Error("Send failed");
    }, false)).rejects.toThrow("Send failed");
    const messages: string[] = [];
    expect(await dispatchComposerSlashSubmission(submission, context, progress, async (content) => {
      messages.push(content);
    }, false)).toBe(true);
    expect(bound).toEqual(["telegram"]);
    expect(messages).toEqual(["Hello\n\nSecond paragraph"]);
  });
  for (const bridge of ["discord", "telegram", "whatsapp"] as const) {
    test(`/${bridge} connects the current desktop session without a model turn`, async () => {
      const connected: string[] = [];
      const { context, messages } = makeContext({
        connectBridgeSession: async (id) => { connected.push(id); },
      });
      const result = await dispatchSlashCommand(`/${bridge}`, context);
      expect(result.handled).toBe(true);
      expect(result.forwardMessage).toBeUndefined();
      expect(connected).toEqual([bridge]);
      expect(messages.join(" ")).toContain("connected to this session");
    });

    test(`/${bridge} cannot move a tag through remote ingress`, async () => {
      const connected: string[] = [];
      const { context } = makeContext({
        transport: "bridge",
        connectBridgeSession: async (id) => { connected.push(id); },
      });
      await dispatchSlashCommand(`/${bridge}`, context);
      expect(connected).toEqual([]);
    });

    test(`/${bridge} with trailing text keeps the draft and explains how to connect`, async () => {
      const connected: string[] = [];
      const { context, messages } = makeContext({
        connectBridgeSession: async (id) => { connected.push(id); },
      });
      const result = await dispatchSlashCommand(`/${bridge} Hello`, context);
      expect(result.keepInput).toBe(true);
      expect(connected).toEqual([]);
      expect(messages).toEqual([`/${bridge} connects the current Code Dweller conversation and takes no arguments.`]);
    });
  }
  test("connection failures keep the command for correction", async () => {
    const { context, messages } = makeContext({
      connectBridgeSession: async () => { throw new Error("Choose a model first."); },
    });
    const result = await dispatchSlashCommand("/discord", context);
    expect(result.keepInput).toBe(true);
    expect(messages.join(" ")).toContain("Choose a model first.");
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
    const result = await dispatchSlashCommand("/agentic-planning build the exporter", context);
    expect(sent).toEqual([{ id: "agentic-planning-skill", args: "build the exporter" }]);
    // A successful send clears the composer (keepInput false).
    expect(result.keepInput).toBe(false);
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
