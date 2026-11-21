import { expect, test } from "bun:test";
import { createDetachedTokenReplay } from "./detachedGenerationReattachment";
import type { InferenceTokenPayload } from "../ipc/inference";

const token = (seq: number, value: string): InferenceTokenPayload =>
  ({ requestId: "req-1", seq, kind: "content", token: value });

test("snapshot plus concurrent live events are applied in sequence without duplicate output", () => {
  const received: string[] = [];
  const replay = createDetachedTokenReplay((value) => received.push(value.token));
  replay.receive(token(4, "D"));
  replay.receive(token(5, "E"));
  replay.replay([token(3, "C"), token(1, "A"), token(2, "B"), token(4, "D")]);
  replay.receive(token(6, "F"));
  replay.receive(token(3, "duplicate"));
  expect(received).toEqual(["A", "B", "C", "D", "E", "F"]);
});

test("stream-reset control event survives replay and is never mistaken for generated text", () => {
  const seen: Array<[number | undefined, string | undefined]> = [];
  const replay = createDetachedTokenReplay((value) => seen.push([value.seq, value.kind]));
  replay.receive({ requestId: "req-1", seq: 9, kind: "content", token: "new answer" });
  replay.replay([
    token(7, "abandoned fragment"),
    { requestId: "req-1", seq: 8, kind: "streamReset", token: "" },
  ]);
  expect(seen).toEqual([[7, "content"], [8, "streamReset"], [9, "content"]]);
});
