import { afterEach, describe, expect, test } from "vitest";
import { readFileSync } from "node:fs";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { act, create } from "react-test-renderer";
import { PlaintextSecretConfirm } from "../components/PlaintextSecretConfirm";
import {
  registerPlaintextSecretConfirmHost,
  requestPlaintextSecretConfirmation,
  settlePlaintextSecretConfirmation,
  settlePlaintextSecretNonsecret,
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
    expect(await confirmed).toBe("share");

    const denied = ask();
    settlePlaintextSecretConfirmation(pendingId(), false);
    expect(await denied).toBe("hidden");
    expect(usePlaintextSecretConfirmStore.getState().pending).toBeNull();
  });

  test("with no modal mounted the answer is no, immediately", async () => {
    expect(await ask()).toBe("hidden");
    expect(usePlaintextSecretConfirmStore.getState().pending).toBeNull();
  });

  test("the host unmounting denies what it was showing", async () => {
    const unregister = registerPlaintextSecretConfirmHost();
    const answer = ask();
    unregister();
    expect(await answer).toBe("hidden");
    expect(usePlaintextSecretConfirmStore.getState()).toMatchObject({ pending: null, hosts: 0 });
  });

  test("a newer request denies the unanswered older one", async () => {
    registerPlaintextSecretConfirmHost();
    const older = ask(1);
    const olderId = pendingId();
    const newer = ask(2);
    expect(await older).toBe("hidden");

    // A late click on the superseded card cannot approve the new request.
    settlePlaintextSecretConfirmation(olderId, true);
    expect(usePlaintextSecretConfirmStore.getState().pending?.step).toBe(2);
    settlePlaintextSecretConfirmation(pendingId(), false);
    expect(await newer).toBe("hidden");
  });

  test("explicit false-positive review is separate from raw-secret approval", async () => {
    registerPlaintextSecretConfirmHost();
    const choice = requestPlaintextSecretConfirmation({
      step: 1, secretCount: 1, requirements,
      locations: [{ kind: "keyword-assignment", line: 1, column: 8 }],
    });
    settlePlaintextSecretNonsecret(pendingId());
    expect(await choice).toBe("not-secret");
    expect(usePlaintextSecretConfirmStore.getState().pending).toBeNull();
  });

  test("false-positive route cannot approve second-step remote exposure", async () => {
    registerPlaintextSecretConfirmHost();
    const choice = ask(2);
    settlePlaintextSecretNonsecret(pendingId());
    expect(usePlaintextSecretConfirmStore.getState().pending?.step).toBe(2);
    settlePlaintextSecretConfirmation(pendingId(), false);
    expect(await choice).toBe("hidden");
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
    expect(markup).toContain("Send the unhidden text to openai?");
    expect(markup).toContain("Send to openai");
    expect(markup).toMatch(/data-plaintext-secret-deny="true"[^>]*autofocus|autofocus[^>]*data-plaintext-secret-deny="true"/i);
  });

  test("identifies automated peer message and detector location without showing matched content", () => {
    const markup = renderToStaticMarkup(
      createElement(PlaintextSecretConfirm, {
        open: true,
        secretCount: 1,
        step: 1,
        requirements,
        origin: "agent",
        originName: "Lisa 39",
        locations: [{ kind: "high-entropy", line: 4, column: 17, redactedContext: "SHA256 result: [hidden] status verified" }],
        revealLocalMatch: () => "local-only-value-never-shown-without-click",
        onConfirm: () => {},
        onDeny: () => {},
      }),
    );
    expect(markup).toContain("Message received from another agent (Lisa 39)");
    expect(markup).toContain("long, random code");
    expect(markup).toContain("SHA256 result: [hidden] status verified");
    expect(markup).toContain("Show detected text on this screen only");
    expect(markup).toContain("line 4, column 17");
    expect(markup).toContain("Keep hidden (recommended)");
    expect(markup).not.toContain("local-only-value-never-shown-without-click");
  });

  test("first-step dialog offers an explicit false-positive option, never on provider exposure", () => {
    const props = {
      open: true, secretCount: 1, requirements,
      locations: [{ kind: "keyword-assignment", line: 1, column: 12 }],
      onNotSecret: () => {}, onConfirm: () => {}, onDeny: () => {},
    };
    const first = renderToStaticMarkup(createElement(PlaintextSecretConfirm, { ...props, step: 1 }));
    expect(first).toContain('data-plaintext-not-secret="true"');
    expect(first).toContain("This is not a secret");
    const remote = renderToStaticMarkup(createElement(PlaintextSecretConfirm, { ...props, step: 2 }));
    expect(remote).not.toContain('data-plaintext-not-secret="true"');
  });

  test("local inspection only reveals on explicit click and does not approve sharing", async () => {
    const previousDocument = globalThis.document;
    const previousAct = (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT;
    Object.defineProperty(globalThis, "document", {
      configurable: true,
      value: { addEventListener: () => {}, removeEventListener: () => {} },
    });
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    let approvals = 0;
    try {
      let renderer: ReturnType<typeof create> | undefined;
      await act(async () => {
        renderer = create(createElement(PlaintextSecretConfirm, {
          open: true,
          step: 1,
          secretCount: 1,
          requirements,
          locations: [{ kind: "high-entropy", line: 2, column: 93, redactedContext: "sha256: [hidden]" }],
          revealLocalMatch: () => "actual-sensitive-match",
          onConfirm: () => { approvals++; },
          onDeny: () => {},
        }));
      });
      expect(JSON.stringify(renderer!.toJSON())).not.toContain("actual-sensitive-match");
      const reveal = renderer!.root.findByProps({ "data-local-secret-reveal": 0 });
      await act(async () => { reveal.props.onClick(); });
      expect(JSON.stringify(renderer!.toJSON())).toContain("actual-sensitive-match");
      expect(approvals).toBe(0);
      await act(async () => { reveal.props.onClick(); });
      expect(JSON.stringify(renderer!.toJSON())).not.toContain("actual-sensitive-match");
      await act(async () => { renderer!.unmount(); });
    } finally {
      Object.defineProperty(globalThis, "document", { configurable: true, value: previousDocument });
      (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = previousAct;
    }
  });
});

describe("the send flow uses the modal, not window.confirm", () => {
  test("chatHistoryStore asks through the confirmation store for both steps", () => {
    const source = readFileSync(new URL("./chatHistoryStore.ts", import.meta.url), "utf8");
    expect(source).not.toContain("window.confirm");
    expect(source.match(/requestPlaintextSecretConfirmation\(/g)?.length).toBe(2);
    expect(source).toContain('origin: successorNonHuman?.kind ?? "chat"');
  });
});
