import { afterEach, describe, expect, test } from "vitest";
import { readFileSync } from "node:fs";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { PlaintextSecretConfirm } from "../components/PlaintextSecretConfirm";
import {
  registerPlaintextSecretConfirmHost,
  requestPlaintextSecretConfirmation,
  settlePlaintextSecretConfirmation,
  usePlaintextSecretConfirmStore,
} from "./plaintextSecretConfirmStore";

const requirements = {
  requestId: "req-1",
  requiresSecondConfirmation: true,
  provider: "openai",
  firstWarning: "The model will see this raw secret.",
  secondWarning: "This raw secret will be sent to openai.",
};

function ask(step: 1 | 2 = 1) {
  return requestPlaintextSecretConfirmation({ step, secretCount: 1, requirements });
}

function pendingId(): number {
  const pending = usePlaintextSecretConfirmStore.getState().pending;
  if (!pending) throw new Error("expected a pending confirmation");
  return pending.id;
}

afterEach(() => {
  usePlaintextSecretConfirmStore.setState({ pending: null, hosts: 0 });
});

describe("only an explicit confirm approves a plaintext grant", () => {
  test("confirm resolves true; deny resolves false", async () => {
    registerPlaintextSecretConfirmHost();
    const confirmed = ask();
    settlePlaintextSecretConfirmation(pendingId(), true);
    expect(await confirmed).toBe(true);

    const denied = ask();
    settlePlaintextSecretConfirmation(pendingId(), false);
    expect(await denied).toBe(false);
    expect(usePlaintextSecretConfirmStore.getState().pending).toBeNull();
  });

  test("with no modal mounted the answer is no, immediately", async () => {
    expect(await ask()).toBe(false);
    expect(usePlaintextSecretConfirmStore.getState().pending).toBeNull();
  });

  test("the host unmounting denies what it was showing", async () => {
    const unregister = registerPlaintextSecretConfirmHost();
    const answer = ask();
    unregister();
    expect(await answer).toBe(false);
    expect(usePlaintextSecretConfirmStore.getState()).toMatchObject({ pending: null, hosts: 0 });
  });

  test("a newer request denies the unanswered older one", async () => {
    registerPlaintextSecretConfirmHost();
    const older = ask(1);
    const olderId = pendingId();
    const newer = ask(2);
    expect(await older).toBe(false);

    // A late click on the superseded card cannot approve the new request.
    settlePlaintextSecretConfirmation(olderId, true);
    expect(usePlaintextSecretConfirmStore.getState().pending?.step).toBe(2);
    settlePlaintextSecretConfirmation(pendingId(), false);
    expect(await newer).toBe(false);
  });
});

describe("the modal defaults to keeping the secret vaulted", () => {
  test("Keep vaulted is focused first and the second step names the provider", () => {
    const markup = renderToStaticMarkup(
      createElement(PlaintextSecretConfirm, {
        open: true,
        secretCount: 1,
        step: 2,
        requirements,
        onConfirm: () => {},
        onDeny: () => {},
      }),
    );
    expect(markup).toContain('role="alertdialog"');
    expect(markup).toContain("This secret will leave your machine to openai");
    expect(markup).toContain("Send to openai");
    expect(markup).toMatch(/data-plaintext-secret-deny="true"[^>]*autofocus|autofocus[^>]*data-plaintext-secret-deny="true"/i);
  });
});

describe("the send flow uses the modal, not window.confirm", () => {
  test("chatHistoryStore asks through the confirmation store for both steps", () => {
    const source = readFileSync(new URL("./chatHistoryStore.ts", import.meta.url), "utf8");
    expect(source).not.toContain("window.confirm");
    expect(source.match(/requestPlaintextSecretConfirmation\(/g)?.length).toBe(2);
  });
});
