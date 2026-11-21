import { describe, expect, test } from "bun:test";
import {
  dispatchSlashCommand,
  dispatchComposerSlashSubmission,
  buildSlashPalette,
  composerSlashSubmission,
  displayExtensionName,
  extractActiveInvocationToken,
  extractActiveSlashToken,
  findEmbeddedSlashCommands,
  replaceActiveSlashToken,
  resolveSlashCommand,
  skillSlashCommandDefinitions,
  slashTokenEndingAt,
  type SlashCommandContext,
} from "./slashCommands";

const chip = (name: string, token = `/${name}`) => ({ token, definition: resolveSlashCommand(name)! });

test("selected chips run in order while only the message is shown in the transcript", () => {
  const message = "How would a live coaching tool work?\n\nI tested the live vision capabilities.";
  const submission = composerSlashSubmission(message, [chip("telegram"), chip("compact"), chip("allow")]);
  expect(submission.commands.map(({ input }) => input)).toEqual(["/telegram", "/compact", "/allow"]);
  expect(submission.visibleMessage).toBe(message);
  expect(submission.message).toBe(message);
});

test("inline commands stay in the transcript and do not consume prose as unsupported arguments", () => {
  const message = "How would a live coaching tool work?\n\nI tested the live vision capabilities.";
  const typed = `/telegram /compact /allow ${message}`;
  const submission = composerSlashSubmission(typed, []);
  expect(submission.commands.map(({ input }) => input)).toEqual(["/telegram", "/compact", "/allow"]);
  expect(submission.visibleMessage).toBe(typed);
  expect(submission.message).toBe(message);
});

test("argument-taking chips still receive their arguments and command-only submissions have no prose", () => {
  const steering = composerSlashSubmission("Try another approach", [chip("steer")]);
  expect(steering.commands[0].input).toBe("/steer Try another approach");
  expect(steering.visibleMessage).toBe("Try another approach");
  expect(steering.message).toBe("");
  const connect = composerSlashSubmission("", [chip("telegram")]);
  expect(connect.commands[0].input).toBe("/telegram");
  expect(connect.message).toBe("");
});

test("the compact chip leaves prose for chat and the details chip supplies a directive", () => {
  const prose = "How would live coaching work?\n\nI tested live vision.";
  expect(composerSlashSubmission(prose, [chip("compact")]).message).toBe(prose);
  expect(composerSlashSubmission(`/compact ${prose}`, []).message).toBe(prose);
  const detailed = composerSlashSubmission("Keep the benchmark results", [chip("compact-with-details", "/compact")]);
  expect(detailed.commands[0].input).toBe("/compact Keep the benchmark results");
  expect(detailed.message).toBe("");
});

function planningContext(sendSkill: SlashCommandContext["sendSkill"]): SlashCommandContext {
  return {
    startNewSession: async () => {},
    openModelCenter: () => {},
    interrupt: async () => false,
    steer: async () => false,
    insertAssistantMessage: () => "message-1",
    runCompact: async () => ({ ok: true } as never),
    getSessionGoal: () => null,
    setSessionGoal: async () => {},
    listSkills: async () => [{
      id: "example-skill",
      name: "Example Skill",
      description: "Plan work",
      origin: "installed",
    }],
    readSkill: async () => ({ id: "example-skill", name: "Example Skill", content: "plan" }),
    sendSkill,
    createLoop: async () => ({ ok: false } as never),
    listLoops: async () => [],
    stopLoop: async () => ({ ok: false } as never),
    armPlanFirst: () => {},
    getInteractionMode: () => "code",
  };
}

describe("model-bound slash submissions", () => {
  test("/goal sends its objective once without generating goal notices", async () => {
    const notices: string[] = [];
    const goals: Array<string | null> = [];
    const context = planningContext(async () => undefined);
    context.insertAssistantMessage = (content) => { notices.push(content); return "notice"; };
    context.setSessionGoal = async (goal) => { goals.push(goal); };
    const set = await dispatchSlashCommand("/goal finish Flint LSP integration", context);
    expect(set.forwardMessage).toBe("finish Flint LSP integration");
    expect(goals).toEqual(["finish Flint LSP integration"]);
    const cleared = await dispatchSlashCommand("/goal clear", context);
    expect(cleared.forwardMessage).toBeUndefined();
    expect(goals).toEqual(["finish Flint LSP integration", null]);
    expect(notices).toEqual([]);
  });
  test("bridge /goal retains status-only behavior for its separate transport", async () => {
    const context = planningContext(async () => undefined);
    context.transport = "bridge";
    const response = await dispatchSlashCommand("/goal complete the review", context);
    expect(response.forwardMessage).toBeUndefined();
  });
  test("/stop CODING 1 invokes a session-specific host stop without generating", async () => {
    const targets: string[] = [];
    const notices: string[] = [];
    const context = planningContext(async () => undefined);
    context.stopSession = async (target) => {
      targets.push(target ?? "");
      return { sessionId: "worker-1", stopped: true, cancelledRequests: 1, undeliverable: 0 };
    };
    context.insertAssistantMessage = (text) => { notices.push(text); return "notice-1"; };
    const result = await dispatchSlashCommand("/stop CODING 1", context);
    expect(result.handled).toBe(true);
    expect(result.forwardMessage).toBeUndefined();
    expect(targets).toEqual(["CODING 1"]);
    expect(notices.join(" ")).toContain("Unread messages remain queued");
    expect(notices.join(" ")).not.toContain("undeliverable");
    expect(notices.join(" ")).toContain("Session stopped.");
    expect(notices.join(" ")).not.toContain("worker-1");
  });

  test("/resume targets the named worker without resending queued messages", async () => {
    const targets: string[] = [];
    const context = planningContext(async () => undefined);
    context.resumeSession = async (target) => {
      targets.push(target ?? "");
      return { sessionId: "worker-1", resumed: true };
    };
    context.listResumeTargets = async () => [{ id: "worker-1", name: "CODING 1" }];
    const result = await dispatchSlashCommand("/resume CODING 1", context);
    expect(result.handled).toBe(true);
    expect(result.forwardMessage).toBeUndefined();
    expect(targets).toEqual(["worker-1"]);
  });
  test("/resume with the reported long instruction resumes current session and forwards exactly the instruction", async () => {
    const instruction = "Your handoff says review incomplete, so work is not ready to accept. Please perform a claim-by-claim preservation review against Git HEAD of codebase-analysis-docs/CODEBASE_KNOWLEDGE.md; do not modify other files.";
    const targets: Array<string | undefined> = [];
    const messages: Array<{ visible: string; model?: string }> = [];
    const notices: string[] = [];
    const context = planningContext(async () => undefined);
    context.listResumeTargets = async () => [{ id: "worker-1", name: "CODING 1" }];
    context.resumeSession = async (target) => {
      targets.push(target);
      return { sessionId: "current-session", resumed: true };
    };
    context.insertAssistantMessage = (message) => { notices.push(message); return "notice"; };
    const typed = `/resume ${instruction}`;
    const submission = composerSlashSubmission(typed, []);
    expect(submission.commands).toHaveLength(1);
    expect(submission.message).toBe("");
    const completed = await dispatchComposerSlashSubmission(submission, context, { next: 0, forwarded: [] },
      async (visible, model) => { messages.push({ visible, model }); }, false);
    expect(completed).toBe(true);
    expect(targets).toEqual([undefined]);
    expect(messages).toEqual([{ visible: typed, model: instruction }]);
    expect(notices).toEqual(["Session resumed. Pending messages were preserved and remain available for the next turn."]);
  });
  test("staged /resume forwards prose once, without exposing the slash token to the model", async () => {
    const targets: Array<string | undefined> = [];
    const sends: Array<[string, string | undefined]> = [];
    const context = planningContext(async () => undefined);
    context.listResumeTargets = async () => [];
    context.resumeSession = async (target) => {
      targets.push(target);
      return { sessionId: "main", resumed: false };
    };
    const submission = composerSlashSubmission("Continue the audit.", [chip("resume")]);
    const result = await dispatchComposerSlashSubmission(submission, context, { next: 0, forwarded: [] },
      async (visible, model) => { sends.push([visible, model]); }, false);
    expect(result).toBe(true);
    expect(targets).toEqual([undefined]);
    expect(sends).toEqual([["Continue the audit.", undefined]]);
  });
  test("multiline /resume instructions retain paragraph boundaries in the model request", async () => {
    const instruction = "Review the claim.\n\nVerify Git HEAD and restore removed evidence.\nDo not touch other files.";
    const context = planningContext(async () => undefined);
    context.listResumeTargets = async () => [];
    context.resumeSession = async () => ({ sessionId: "current", resumed: true });
    const submission = composerSlashSubmission(`/resume ${instruction}`, []);
    const sent: string[] = [];
    await dispatchComposerSlashSubmission(submission, context, { next: 0, forwarded: [] },
      async (_visible, model) => { sent.push(model ?? ""); }, false);
    expect(sent).toEqual([instruction]);
  });
  test("/resume preserves exact worker identity and rejects ambiguous worker instructions", async () => {
    const targets: Array<string | undefined> = [];
    const context = planningContext(async () => undefined);
    context.listResumeTargets = async () => [{ id: "worker-1", name: "CODING 1" }];
    context.resumeSession = async (target) => {
      targets.push(target);
      if (target === "DOES NOT EXIST") throw new Error("No worker named 'DOES NOT EXIST' belongs to this session. Use /resume without a worker name for the current session.");
      return { sessionId: "worker-1", resumed: true };
    };
    const named = await dispatchSlashCommand("/resume CODING 1", context);
    expect(named.forwardMessage).toBeUndefined();
    expect(targets).toEqual(["worker-1"]);
    await expect(dispatchSlashCommand("/resume CODING 1 complete the review", context)).rejects.toThrow("not both");
    expect(targets).toEqual(["worker-1"]);
  });
  test("a failed resume never forwards a prompt and preserves the command for retry", async () => {
    const context = planningContext(async () => undefined);
    context.listResumeTargets = async () => [];
    context.resumeSession = async () => { throw new Error("Cannot resume terminal provider"); };
    const submission = composerSlashSubmission("/resume Continue the investigation", []);
    let sent = 0;
    await expect(dispatchComposerSlashSubmission(submission, context, { next: 0, forwarded: [] },
      async () => { sent += 1; }, false)).rejects.toThrow("Cannot resume terminal provider");
    expect(sent).toBe(0);
  });
  test("bridge /resume with instructions also returns a model turn rather than treating prose as a worker", async () => {
    const instruction = "Continue verifying Git HEAD against the saved review.";
    const context = planningContext(async () => undefined);
    const targets: Array<string | undefined> = [];
    context.transport = "bridge";
    context.listResumeTargets = async () => [{ id: "worker-1", name: "CODING 1" }];
    context.resumeSession = async (target) => {
      targets.push(target);
      return { sessionId: "current", resumed: true };
    };
    const result = await dispatchSlashCommand(`/resume ${instruction}`, context);
    expect(targets).toEqual([undefined]);
    expect(result.forwardMessage).toBe(instruction);
    expect(result.keepInput).toBe(false);
  });
  test("does not restore a prompt after skill dispatch has started and then fails", async () => {
    const result = await dispatchSlashCommand(
      "/example-skill inspect the repository",
      planningContext(async () => { throw new Error("model failed"); }),
    );

    expect(result.handled).toBe(true);
    expect(result.keepInput).toBe(false);
  });

  test("/plan forwards an inline request into the plan workflow", async () => {
    const result = await dispatchSlashCommand(
      "/plan now implement",
      planningContext(async () => undefined),
    );

    // The slash dispatcher owns arming; the composer owns forwarding. The
    // dispatcher exposes the exact request so the UI cannot lose it.
    expect(result.forwardMessage).toBe("now implement");
    expect(result.keepInput).toBe(false);
    expect(result.handled).toBe(true);
  });
});

describe("readable skills catalog", () => {
  test("the default desktop catalog is a short Markdown list rather than one merged paragraph", async () => {
    const notices: string[] = [];
    const context = planningContext(async () => undefined);
    const skills = Array.from({ length: 29 }, (_, index) => ({
      id: `plugin:skill-${index + 1}`,
      name: `skill-${index + 1}`,
      description: `This skill does useful work ${index + 1}. ` + "A lengthy description about additional features ".repeat(8),
      origin: "plugin" as const,
    }));
    context.listSkills = async () => skills;
    context.insertAssistantMessage = (value) => { notices.push(value); return "notice"; };
    const result = await dispatchSlashCommand("/skills", context);

    expect(result).toMatchObject({ handled: true, keepInput: false });
    expect(notices).toHaveLength(1);
    const output = notices[0];
    expect(output).toContain("**Skills** (29 available)");
    expect(output).toContain("- `/plugin:skill-1` —");
    expect(output).toContain("- `/plugin:skill-10` —");
    expect(output).not.toContain("- `/plugin:skill-11` —");
    expect(output.match(/^- `\/plugin:skill-/gm)).toHaveLength(10);
    expect(output).toContain("Showing 10 of 29.");
    expect(output).toContain("type `$` in the composer");
    const firstLine = output.split("\n").find((line) => line.startsWith("- "));
    expect(firstLine?.length).toBeLessThan(150);
  });

  test("filtered skills keep a readable row and their exact invocation identity", async () => {
    const notices: string[] = [];
    const context = planningContext(async () => undefined);
    context.listSkills = async () => [
      { id: "mattpocock-skills:code-review", name: "code-review", description: "Review a diff", origin: "plugin" },
      { id: "mattpocock-skills:research", name: "research", description: "Research a question", origin: "plugin" },
    ];
    context.insertAssistantMessage = (value) => { notices.push(value); return "notice"; };
    await dispatchSlashCommand("/skills review", context);
    expect(notices[0]).toContain("- `/mattpocock-skills:code-review` — Review a diff");
    expect(notices[0]).not.toContain("research");
    expect(notices[0]).toContain("Showing 1 skill.");
  });

  test("bridge transport retains a self-contained list without desktop-only picker instructions", async () => {
    const notices: string[] = [];
    const context = planningContext(async () => undefined);
    context.transport = "bridge";
    context.insertAssistantMessage = (value) => { notices.push(value); return "notice"; };
    await dispatchSlashCommand("/skills", context);
    expect(notices[0]).toContain("- `/example`");
    expect(notices[0]).toContain("Run a skill with its listed slash command.");
    expect(notices[0]).not.toContain("type `$`");
  });
});

describe("caret-aware slash token helpers", () => {
  test("finds a slash token after ordinary text at the caret", () => {
    expect(extractActiveSlashToken("please /plan now implement", 12)).toEqual({
      tokenStart: 7,
      tokenEnd: 12,
      query: "plan",
      followsWhitespace: true,
    });
  });

  test("replaces only the active slash token and preserves surrounding text", () => {
    expect(replaceActiveSlashToken("before /pla after", 11, "/plan ")).toEqual({
      draft: "before /plan  after",
      caret: 13,
    });
  });

  test("rejects a slash embedded inside a word", () => {
    expect(extractActiveSlashToken("path/plan", 9)).toBeNull();
  });
});

describe("unified extension composer palettes", () => {
  const entries = [
    {
      id: "quality:review",
      kind: "command" as const,
      namespace: "quality",
      origin: "plugin",
      ownerPluginId: "quality",
      sourceUri: "https://example.test/quality",
      sourceRevision: "abc123",
      packagePath: "commands/review.md",
      version: "1.0.0",
      enabled: true,
      valid: true,
      diagnostics: [],
      digest: "command-digest",
      registryRevision: 7,
      description: "Review a change",
      disableModelInvocation: false,
      argumentHint: "<path>",
    },
    {
      id: "quality:checklist",
      kind: "skill" as const,
      namespace: "quality",
      origin: "plugin",
      ownerPluginId: "quality",
      sourceUri: "https://example.test/quality",
      sourceRevision: "abc123",
      packagePath: "skills/checklist/SKILL.md",
      version: "1.0.0",
      enabled: false,
      valid: true,
      diagnostics: [],
      digest: "skill-digest",
      registryRevision: 7,
      description: "A review checklist",
      disableModelInvocation: false,
      argumentHint: null,
    },
  ];

  test("groups fuzzy command and skill matches and reports unavailable entries", () => {
    const matches = buildSlashPalette("qurv", entries);
    expect(matches.map(({ group, name }) => [group, name])).toEqual([
      ["Commands", "quality:review"],
    ]);

    const all = buildSlashPalette("", entries);
    expect(all.find((item) => item.name === "quality:checklist")).toMatchObject({
      group: "Skills",
      availability: "disabled",
    });
  });

  test("identical plugin and skill names display once without changing the full registry id", () => {
    const skill = {
      ...entries[1], id: "i-have-adhd:i-have-adhd", namespace: "i-have-adhd",
      ownerPluginId: "i-have-adhd", enabled: true,
    };
    const options = [skill];
    expect(displayExtensionName(skill, options)).toBe("i-have-adhd");
    expect(buildSlashPalette("i-have", options)[0]).toMatchObject({
      id: "i-have-adhd:i-have-adhd", name: "i-have-adhd", group: "Skills",
    });
    expect(buildSlashPalette("i-have-adhd:i-have-adhd", options)[0]?.id).toBe(skill.id);
  });

  test("name collisions preserve the qualified plugin skill label", () => {
    const skill = {
      ...entries[1], id: "i-have-adhd:i-have-adhd", namespace: "i-have-adhd",
      ownerPluginId: "i-have-adhd", enabled: true,
    };
    const other = { ...skill, id: "i-have-adhd", namespace: "user", origin: "user", ownerPluginId: null };
    expect(displayExtensionName(skill, [skill, other])).toBe("i-have-adhd:i-have-adhd");
    expect(buildSlashPalette("", [skill, other]).find((item) => item.id === skill.id)?.collision).toBe(true);
  });

  test("marks same-name built-in and namespaced commands as collisions", () => {
    const matches = buildSlashPalette("plan", [{
      ...entries[0],
      id: "workflow:plan",
      namespace: "workflow",
      description: "Plan a workflow",
    }]).filter((item) => item.name === "plan" || item.name === "workflow:plan");
    expect(matches.map((item) => item.collision)).toEqual([true, true]);
  });

  test("opens a skill query at the caret inside a multiline message", () => {
    expect(extractActiveInvocationToken("first line\nuse $quality:che now", 27, "$"))
      .toMatchObject({ tokenStart: 15, query: "quality:che", followsWhitespace: true });
  });
});

describe("commands are commands wherever they are written", () => {
  test("a command mid-sentence still resolves, with the surrounding prose as its arguments", () => {
    const found = findEmbeddedSlashCommands("check the repo then /plan ship the release");
    expect(found).toHaveLength(1);
    expect(found[0].command.name).toBe("plan");
    expect(found[0].rest).toBe("check the repo then ship the release");
  });

  test("several commands each own the prose that follows them, in order", () => {
    const found = findEmbeddedSlashCommands("/mode agentic then /plan wire the bridge");
    expect(found.map((entry) => entry.command.name)).toEqual(["mode", "plan"]);
    expect(found[0].rest).toBe("agentic then");
    expect(found[1].rest).toBe("wire the bridge");
  });

  test("an unknown slash token stays prose", () => {
    expect(findEmbeddedSlashCommands("read src/plan and /nope keep going")).toHaveLength(0);
  });

  test("a slash inside a word or path is never a command", () => {
    expect(findEmbeddedSlashCommands("open docs/plan.md")).toHaveLength(0);
  });

  test("backspace at a token's trailing edge targets the whole token", () => {
    expect(slashTokenEndingAt("before /plan", 12)).toEqual({ start: 7, end: 12, name: "plan" });
    expect(slashTokenEndingAt("before /plan after", 12)).toEqual({ start: 7, end: 12, name: "plan" });
    expect(slashTokenEndingAt("before /plan", 10)).toBeNull();
  });
});

describe("an embedded command keeps the user's sentence intact", () => {
  test("/plan forwards the complete typed sentence and arms planning once", async () => {
    const typed = "I need you to /plan a way to implement this cleanly";
    const [embedded] = findEmbeddedSlashCommands(typed);
    let armed = 0;
    const result = await dispatchSlashCommand(`${embedded.token} ${embedded.rest}`, {
      ...planningContext(async () => undefined),
      armPlanFirst: () => { armed += 1; },
      visibleMessage: typed,
    });
    expect(result.forwardMessage).toBe(typed);
    expect(armed).toBe(1);
  });

  test("the skill receives clean arguments while the transcript keeps the whole line", async () => {
    const sent: Array<{ args: string; visible?: string }> = [];
    const context = planningContext(async (_skill, args, visible) => {
      sent.push({ args, visible });
    });
    const typed = 'i need to test the flow, use /example-skill 1 task 1 write a file';
    const skillCommands = skillSlashCommandDefinitions([
      { id: "example-skill", name: "Example skill", description: "plan", origin: "user" },
    ]);
    const [embedded] = findEmbeddedSlashCommands(typed, skillCommands);
    expect(embedded.tokenStart).toBeGreaterThan(0);

    await dispatchSlashCommand(`${embedded.token} ${embedded.rest}`, {
      ...context,
      visibleMessage: typed,
    });

    expect(sent).toHaveLength(1);
    // Arguments drop the token; the message the user sees does not.
    expect(sent[0].args).toBe("i need to test the flow, use 1 task 1 write a file");
    expect(sent[0].visible).toBe(typed);
  });

  test("invalid skill packages never become slash commands", () => {
    const commands = skillSlashCommandDefinitions([
      { id: "valid-skill", name: "Valid", description: "Ready", origin: "user" },
      { id: "invalid-skill", name: "Invalid", description: "", origin: "user", validationError: "missing instructions" },
    ]);
    expect(commands.map((command) => command.name)).toEqual(["valid"]);
  });
});
