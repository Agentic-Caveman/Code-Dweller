import { expect, test } from "bun:test";
import { isMidStreamTransportFailurePayload } from "./inference";

test("exhausted chat stream errors rewind abandoned output on both read and idle failure", () => {
  for (const failureStage of ["chat_completion_stream_read", "chat_completion_stream_idle"]) {
    expect(isMidStreamTransportFailurePayload({
      requestId: "chat-request",
      error: "stream closed unexpectedly",
      failureCode: "transport_disconnected",
      failureSource: "transport",
      failureStage,
      responseStarted: true,
      locallyCancelled: false,
    })).toBe(true);
  }
});

test("pre-response errors, Stop, and unrelated failures do not discard partial output", () => {
  const interrupted = {
    requestId: "chat-request",
    error: "stream closed unexpectedly",
    failureSource: "transport",
    failureStage: "chat_completion_stream_read",
    responseStarted: true,
  };
  expect(isMidStreamTransportFailurePayload({ ...interrupted, responseStarted: false })).toBe(false);
  expect(isMidStreamTransportFailurePayload({ ...interrupted, locallyCancelled: true })).toBe(false);
  expect(isMidStreamTransportFailurePayload({ ...interrupted, failureStage: "chat_completion_request_send" })).toBe(false);
  expect(isMidStreamTransportFailurePayload({ ...interrupted, failureSource: "provider_http" })).toBe(false);
  expect(isMidStreamTransportFailurePayload({ ...interrupted, failureStage: "subscription_stream_read" })).toBe(true);
});
