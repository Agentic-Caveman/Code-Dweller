import { describe, expect, test } from "bun:test";
import {
  dispatchSlashCommand,
  extractActiveSlashToken,
  findEmbeddedSlashCommands,
  replaceActiveSlashToken,
  skillSlashCommandDefinitions,
  slashTokenEndingAt,
  type SlashCommandContext,
} from "./slashCommands";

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
});
