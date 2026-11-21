import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const source = readFileSync(
  new URL("../src/components/ModelControlCenter.tsx", import.meta.url),
  "utf8",
);
const setupStart = source.indexOf("<li><strong>Install messaging support.</strong>");
const setupEnd = source.indexOf("</>", setupStart);
const setup = source.slice(setupStart, setupEnd).replace(/<[^>]+>/g, "");

describe("Discord setup instructions", () => {
  test("explain app creation and private bot-token setup", () => {
    expect(setupStart).toBeGreaterThan(-1);
    expect(setupEnd).toBeGreaterThan(setupStart);
    expect(setup).toContain("Applications → New Application");
    expect(setup).toContain("review and accept Discord’s developer terms");
    expect(setup).toContain("Privileged Gateway Intents");
    expect(setup).toContain("Message Content Intent");
    expect(setup).toContain("Reset Token");
    expect(setup).toContain("do not paste it into a chat");
    expect(setup).toContain("Resetting the token invalidates the previous one");
  });

  test("distinguish adding the bot account from installing commands", () => {
    expect(setup).toContain("Installation Contexts");
    expect(setup).toContain("Discord Provided Link");
    expect(setup).toContain("Default Install Settings → Guild Install → Scopes");
    expect(setup).toContain("confirm that a bot tag appears in the field");
    expect(setup).toContain("applications.commands alone does not add the bot account");
    expect(setup).toContain("Continue → Authorize");
    expect(setup).toContain("Server Settings → Members");
    expect(setup).toContain("Integrations alone does not confirm");
    expect(setup).toContain("open the link again and authorize it with that scope selected");
  });

  test("require no extra server permissions and describe direct messages only", () => {
    expect(setup).toContain("Leave Permissions empty");
    expect(setup).toContain("no additional server-channel permissions");
    expect(setup).toContain("Do not select Administrator");
    expect(setup).toContain("does not need access to a private channel");
    expect(setup).toContain("only processes direct messages to the bot");
    expect(setup).toContain("not messages in server channels or threads");
  });

  test("use actual account controls and bind the conversation in Code Dweller", () => {
    expect(setup).toContain("Find Developer Mode using the settings search");
    expect(setup).not.toContain("User Settings → Advanced → Developer Mode");
    expect(setup).toContain("Copy User ID");
    expect(setup).toContain("under Accounts");
    expect(setup).toContain("Your Discord user ID and click Add sender");
    expect(setup).toContain("Use your own user ID—not the bot’s ID");
    expect(setup).toContain("select a working model");
    expect(setup).toContain("send /discord in that conversation—not in Discord");
    expect(setup).toContain("conversation’s model and project");
    expect(setup).toContain("Keep Code Dweller running");
  });
});
