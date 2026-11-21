import { describe, expect, test } from "vitest";
import type { CanonicalModel } from "../models/modelCatalog";
import type { ModelSwitchProvenance } from "../ipc/executionStream";
import { modelSwitchPresentation } from "./modelSwitchPresentation";

const localId = "jegreene/Swift-1.5-Qwen3.8-27B-heretic-GSQ-RCO-GGUF/Swift-1.5-Qwen3.8-27B-heretic-GSQ-RCO-IQ3_S-mtp.gguf";
const models: CanonicalModel[] = [
  {
    key: "subscription:chatgpt:gpt-6-luna", kind: "subscription", providerId: "chatgpt",
    modelId: "gpt-6-luna", label: "GPT-6-Luna", providerLabel: "ChatGPT",
  } as CanonicalModel,
  {
    key: `local:local:${localId}`, kind: "local", providerId: "local",
    modelId: localId, label: "Swift Heretic", detail: "27B · IQ3_S · 11.3 GB",
    providerLabel: "Local",
  } as CanonicalModel,
];

describe("model switch compact identity", () => {
  test("reuses the existing catalog's displayed names and local model details", () => {
    const record: ModelSwitchProvenance = {
      type: "modelSwitched", sessionId: "sess-a", requestId: "chat-1",
      fromModelId: "gpt-6-luna", toModelId: localId,
      reason: "in_session_model_change_auto_authorized",
    };
    expect(modelSwitchPresentation(record, models)).toMatchObject({
      heading: "Automatic model switch",
      detail: "GPT-6-Luna → Swift Heretic 27B IQ3_S",
    });
  });

  test("retains distinct Pulse and reasoning event meanings without exposing internal ids", () => {
    const pulse: ModelSwitchProvenance = {
      type: "modelSwitched", sessionId: "sess-pulse-1",
      fromModelId: localId, toModelId: "gpt-6-luna", reason: "terminal_model_failure",
    };
    expect(modelSwitchPresentation(pulse, models)).toMatchObject({
      heading: "Pulse model fallback",
      detail: "Swift Heretic 27B IQ3_S → GPT-6-Luna",
    });
    const reasoning: ModelSwitchProvenance = {
      ...pulse, toModelId: localId, fromReasoningEffort: "medium",
      toReasoningEffort: "high", reason: "in_session_model_change_auto_authorized",
    };
    expect(modelSwitchPresentation(reasoning, models).heading).toBe("Reasoning setting changed");
  });
});
