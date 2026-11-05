// Model-driven "answer -> spoken prose" rewrite, shared by the messaging-bridge
// voice replies and the in-app "Read Aloud" control. A short low-level inference
// pass reformats a verbose markdown answer into natural TTS-friendly speech
// (the same intent as the user's /tts skill). Falls back to the deterministic
// client-side sanitizer when no model is loaded or the pass fails, so callers
// always get speakable text. This never touches the chat timeline — the visible
// answer is unchanged.

import {
  createInferenceRequestId,
  inferenceGenerate,
  inferenceGetStatus,
  isStreamResetToken,
  listenInferenceTokens,
} from "../ipc/inference";
import { toSpokenProse } from "./spokenText";

const SPEECH_SYSTEM_PROMPT =
  "You convert an assistant's chat reply into a version suitable for text-to-speech playback. " +
  "Remove all markdown and formatting. Replace code blocks with a one-sentence spoken description of what the code does. " +
  "Summarize long lists or tables into flowing sentences. Keep it natural and conversational, as if speaking aloud. " +
  "Preserve the meaning and any direct answer. Output ONLY the spoken version with no preamble, labels, or commentary.";

/** Drop a leading "Here is the spoken version:"-style label line if the model adds one. */
function stripPreamble(text: string): string {
  const newline = text.indexOf("\n");
  if (newline > 0 && newline < 60) {
    const firstLine = text.slice(0, newline).trim();
    if (firstLine.endsWith(":")) return text.slice(newline + 1).trim();
  }
  return text;
}

/**
 * Rewrite a markdown answer into natural TTS-friendly speech via the loaded
 * model. Returns null when no model is loaded or the pass fails.
 */
export async function rewriteForSpeech(
  answer: string,
  sessionId: string | null,
): Promise<string | null> {
  try {
    const status = await inferenceGetStatus(sessionId ?? undefined);
    if (!status.loaded) return null;
    const requestId = createInferenceRequestId("read-aloud-tts");
    let content = "";
    const unlisten = await listenInferenceTokens((payload) => {
      if (payload.requestId !== requestId) return;
      // streamReset is control state, not provider output: the rewrite pass's
      // transport died mid-stream and the backend regenerated it. Without
      // this, the accumulator would produce "abandoned partial" + "full
      // rewrite" as one corrupted TTS string.
      if (isStreamResetToken(payload)) {
        content = "";
        return;
      }
      if ((payload.kind ?? "content") === "content") content += payload.token;
    });
    try {
      await inferenceGenerate(
        [
          { role: "system", content: SPEECH_SYSTEM_PROMPT },
          { role: "user", content: answer },
        ],
        { maxTokens: 600, temperature: 0.3, suppressThinking: true, enableTools: false },
        requestId,
        undefined,
        // The owner is not optional. This pass is the session's own model
        // rewriting the session's own answer; registering it without a session
        // made it an "ownerless run" whose Stop button the UI had to disable,
        // which is why a kill-every-session control had to exist at all.
        sessionId ?? undefined,
      );
    } finally {
      unlisten();
    }
    return stripPreamble(content.trim()) || null;
  } catch (error) {
    console.error("speech rewrite failed; falling back to sanitizer", error);
    return null;
  }
}

/**
 * Model rewrite with deterministic fallback so callers always get speakable
 * text. Prefer this from UI call sites.
 */
export async function getSpokenText(
  answer: string,
  sessionId: string | null,
): Promise<string> {
  const rewritten = await rewriteForSpeech(answer, sessionId);
  return rewritten ?? toSpokenProse(answer);
}
