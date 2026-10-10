import { expect, test } from "bun:test";
import { activeAgentMention, agentMentionSpans } from "./agentMentions";

const agents = [
  { sessionId: "old", displayName: "Caveman 10" },
  { sessionId: "lisa", displayName: "Lisa 38" },
  { sessionId: "long", displayName: "Caveman 100" },
  { sessionId: "custom", displayName: "Dr. Ada 7" },
];

test("an agent name alone is a nonselectable hint; only an exact existing numbered handle resolves", () => {
  expect(activeAgentMention("@Lisa", 5, agents, "Lisa")?.target).toBeNull();
  expect(activeAgentMention("@Lisa", 5, agents, "Lisa")?.label).toBe("@Lisa N");
  expect(activeAgentMention("@Lisa 3", 7, agents, "Lisa")?.target).toBeNull();
  expect(activeAgentMention("@Lisa 38", 8, agents, "Lisa")?.target?.sessionId).toBe("lisa");
  expect(activeAgentMention("@Lisa 39", 8, agents, "Lisa")?.target).toBeNull();
  expect(activeAgentMention("@", 1, [], "Lisa")?.label).toBe("@Lisa N");
});

test("matches saved custom and historical names without assuming the current preference", () => {
  expect(activeAgentMention("with @Caveman 10", 16, agents, "Lisa")?.target?.sessionId).toBe("old");
  expect(activeAgentMention("@Dr. Ada 7", 10, agents, "Lisa")?.target?.sessionId).toBe("custom");
  expect(activeAgentMention("mail@Lisa 38", 12, agents, "Lisa")).toBeNull();
  expect(activeAgentMention("@src/App.tsx", 12, agents, "Lisa")).toBeNull();
  expect(activeAgentMention("@Lisa 38 continue", 17, agents, "Lisa")).toBeNull();
  expect(activeAgentMention("@Lisa 38 after", 8, agents, "Lisa")?.target?.sessionId).toBe("lisa");
});

test("does not complete a numeric prefix until a separator or explicit Tab selection", () => {
  expect(agentMentionSpans("@Caveman 10", agents)).toEqual([]);
  expect(agentMentionSpans("@Caveman 100", agents)[0]?.agent.sessionId).toBe("long");
  expect(agentMentionSpans("@Caveman 10 ", agents)[0]?.agent.sessionId).toBe("old");
  expect(agentMentionSpans("@Caveman 1000", agents)).toEqual([]);
  expect(agentMentionSpans("@Lisa", agents)).toEqual([]);
  expect(agentMentionSpans("@Lisa 38, please", agents)[0]?.agent.sessionId).toBe("lisa");
});

test("ambiguous saved handles never resolve to an arbitrary session", () => {
  const duplicate = [...agents, { sessionId: "duplicate", displayName: "Lisa 38" }];
  expect(activeAgentMention("@Lisa 38", 8, duplicate, "Lisa")?.target).toBeNull();
  expect(agentMentionSpans("@Lisa 38", duplicate)).toEqual([]);
});
