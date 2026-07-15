import { create } from "zustand";
import { listen } from "@tauri-apps/api/event";
import {
  ttsSpeak,
  ttsStop,
  hasTauriRuntime,
  TTS_PLAYBACK_FINISHED_EVENT,
  type TtsPlaybackFinishedPayload,
} from "../ipc/tts";

// Tracks whether chat/system speech is currently playing so the composer and
// per-message "Read Aloud" control can surface stop affordances. The backend
// owns the audio queue and now emits `tts-playback-finished` when the speaker
// actually falls silent (sink drained), so that event — not a length-based
// estimate — clears the speaking flag. A generous watchdog only guards against
// a dropped event; in the dev HTTP fallback (no Tauri event bridge) it degrades
// to a length estimate so the control still clears.
const AUTO_READ_ALOUD_KEY = "codedweller.autoReadAloud";

function loadAutoReadAloud(): boolean {
  try {
    return globalThis.localStorage?.getItem(AUTO_READ_ALOUD_KEY) === "true";
  } catch {
    return false;
  }
}

interface TtsPlaybackState {
  isSpeaking: boolean;
  /** Message whose Read Aloud is playing, if the source was a specific bubble. */
  speakingMessageId: string | null;
  /** When on, every completed assistant turn is auto-read aloud (default off). */
  autoReadAloud: boolean;
  setAutoReadAloud: (enabled: boolean) => void;
  markSpeaking: (speaking: boolean, messageId?: string | null) => void;
  /** On-demand: speak arbitrary text (already spoken-prose), tracking source. */
  speakText: (text: string, messageId?: string | null) => Promise<void>;
  stop: () => Promise<void>;
}

// Watchdog only: the real `tts-playback-finished` event is what normally clears
// the speaking state. This flat cap simply prevents a permanently-stuck stop
// button if that event is ever lost. It is not a speech-length estimate.
const PLAYBACK_WATCHDOG_MS = 20 * 60_000;
let watchdogTimer: ReturnType<typeof setTimeout> | null = null;

function clearWatchdog() {
  if (watchdogTimer) {
    clearTimeout(watchdogTimer);
    watchdogTimer = null;
  }
}

// Dev-only fallback (no Tauri event bridge): ~14 chars/sec, clamped, so the
// control still clears when running against the vite HTTP shim.
function devEstimateMs(text: string): number {
  return Math.min(Math.max((text.length / 14) * 1000, 2500), 600_000);
}

export const useTtsPlaybackStore = create<TtsPlaybackState>((set) => ({
  isSpeaking: false,
  speakingMessageId: null,
  autoReadAloud: loadAutoReadAloud(),
  setAutoReadAloud: (enabled) => {
    try {
      globalThis.localStorage?.setItem(AUTO_READ_ALOUD_KEY, enabled ? "true" : "false");
    } catch {
      /* ignore persistence failure */
    }
    set({ autoReadAloud: enabled });
  },
  markSpeaking: (speaking, messageId) => {
    clearWatchdog();
    set({ isSpeaking: speaking, speakingMessageId: speaking ? messageId ?? null : null });
  },
  speakText: async (text, messageId) => {
    clearWatchdog();
    set({ isSpeaking: true, speakingMessageId: messageId ?? null });
    try {
      await ttsSpeak(text, "chat");
    } catch {
      set({ isSpeaking: false, speakingMessageId: null });
      return;
    }
    // The backend `tts-playback-finished` event clears this in the real app.
    // Keep only a watchdog (Tauri) or a dev-mode estimate (vite HTTP shim).
    const guardMs = hasTauriRuntime() ? PLAYBACK_WATCHDOG_MS : devEstimateMs(text);
    watchdogTimer = setTimeout(() => {
      watchdogTimer = null;
      set({ isSpeaking: false, speakingMessageId: null });
    }, guardMs);
  },
  stop: async () => {
    clearWatchdog();
    set({ isSpeaking: false, speakingMessageId: null });
    await ttsStop().catch(() => undefined);
  },
}));

/** Imperative helper for non-React modules (chat store TTS lifecycle). */
export const markTtsSpeaking = (speaking: boolean, messageId?: string | null) => {
  useTtsPlaybackStore.getState().markSpeaking(speaking, messageId);
};

/** Imperative stop for slash commands / hotkeys outside React. */
export const stopTtsPlayback = () => useTtsPlaybackStore.getState().stop();

// Subscribe once to the backend's real playback-finished signal. Called from
// the app shell at startup. Clears the speaking/stop UI the moment the speaker
// actually goes silent, so the icon no longer drifts from the audio tail.
let playbackListenerBound = false;
export function initTtsPlaybackFinishedListener(): void {
  if (playbackListenerBound) return;
  playbackListenerBound = true;
  void listen<TtsPlaybackFinishedPayload>(TTS_PLAYBACK_FINISHED_EVENT, () => {
    clearWatchdog();
    useTtsPlaybackStore.getState().markSpeaking(false);
  }).catch(() => {
    // No Tauri event bridge (dev HTTP shim); the per-speak estimate handles it.
    playbackListenerBound = false;
  });
}
