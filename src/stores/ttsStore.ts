import { create } from "zustand";
import {
  ttsConnectCloudProvider,
  ttsDisconnectCloudProvider,
  ttsGeneratePreview,
  ttsGetState,
  ttsRunProbe,
  ttsRunVoiceCloneCheck,
  ttsSaveVoiceProfile,
  ttsSelectEngine,
  ttsSetToggles,
  ttsSpeak,
  ttsTranscribe,
  type TtsEngineId,
  type TtsPreviewResult,
  type TtsProbeSummary,
  type TtsProviderCard,
  type TtsSpeakResult,
  type TtsState,
  type TtsTranscribeResult,
  type TtsVoiceCheckInput,
  type TtsVoiceCheckResult,
} from "../ipc/tts";

interface TtsStore {
  state: TtsState | null;
  providers: TtsProviderCard[];
  lastVoiceCheck: TtsVoiceCheckResult | null;
  lastPreview: TtsPreviewResult | null;
  lastSpeak: TtsSpeakResult | null;
  lastTranscription: TtsTranscribeResult | null;
  statusMessage: string | null;
  error: string | null;
  refresh: () => Promise<TtsState>;
  setChatTts: (enabled: boolean) => Promise<void>;
  setSystemVoice: (enabled: boolean) => Promise<void>;
  selectEngine: (engine: TtsEngineId) => Promise<void>;
  connectCloud: (provider: TtsEngineId, apiKey: string) => Promise<void>;
  disconnectCloud: (provider: TtsEngineId) => Promise<void>;
  runVoiceCheck: (input: TtsVoiceCheckInput) => Promise<TtsVoiceCheckResult>;
  preview: (text: string) => Promise<TtsPreviewResult>;
  saveVoice: (refAudioPath: string, refText: string) => Promise<void>;
  speak: (text: string, channel: "chat" | "system", forceCpu?: boolean) => Promise<TtsSpeakResult>;
  transcribe: (fixture?: string, audioPath?: string) => Promise<TtsTranscribeResult>;
  runVerificationProbe: () => Promise<TtsProbeSummary>;
}

function replaceProvider(providers: TtsProviderCard[], next: TtsProviderCard) {
  return providers.map((provider) => (provider.id === next.id ? next : provider));
}

function errorMessage(error: unknown) {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) return String((error as { message?: unknown }).message);
  return "TTS command failed.";
}

export const useTtsStore = create<TtsStore>((set, get) => ({
  state: null,
  providers: [],
  lastVoiceCheck: null,
  lastPreview: null,
  lastSpeak: null,
  lastTranscription: null,
  statusMessage: null,
  error: null,

  refresh: async () => {
    const state = await ttsGetState();
    set({ state, providers: state.providers, error: null });
    return state;
  },

  setChatTts: async (enabled) => {
    try {
      const settings = await ttsSetToggles({ chatTtsEnabled: enabled });
      set((state) => ({
        state: state.state ? { ...state.state, settings } : state.state,
        statusMessage: `Chat TTS ${enabled ? "enabled" : "disabled"}`,
        error: null,
      }));
      void get().refresh().catch(() => undefined);
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  setSystemVoice: async (enabled) => {
    try {
      const settings = await ttsSetToggles({ systemVoiceEnabled: enabled });
      set((state) => ({
        state: state.state ? { ...state.state, settings } : state.state,
        statusMessage: `System voice ${enabled ? "enabled" : "disabled"}`,
        error: null,
      }));
      void get().refresh().catch(() => undefined);
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  selectEngine: async (engine) => {
    try {
      const settings = await ttsSelectEngine(engine);
      set((state) => ({
        state: state.state ? { ...state.state, settings } : state.state,
        statusMessage: `${engine} selected`,
        error: null,
      }));
      void get().refresh().catch(() => undefined);
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  connectCloud: async (provider, apiKey) => {
    try {
      const next = await ttsConnectCloudProvider({ provider, apiKey });
      set((state) => ({
        providers: replaceProvider(state.providers, next),
        statusMessage: `${next.label} connected`,
        error: null,
      }));
      void get().refresh().catch(() => undefined);
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  disconnectCloud: async (provider) => {
    try {
      const next = await ttsDisconnectCloudProvider(provider);
      set((state) => ({
        providers: replaceProvider(state.providers, next),
        statusMessage: `${next.label} disconnected`,
        error: null,
      }));
      void get().refresh().catch(() => undefined);
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  runVoiceCheck: async (input) => {
    const result = await ttsRunVoiceCloneCheck(input);
    set({ lastVoiceCheck: result, statusMessage: result.message, error: null });
    void get().refresh().catch(() => undefined);
    return result;
  },

  preview: async (text) => {
    const result = await ttsGeneratePreview(text);
    set({ lastPreview: result, statusMessage: "Preview generated", error: null });
    void get().refresh().catch(() => undefined);
    return result;
  },

  saveVoice: async (refAudioPath, refText) => {
    const settings = await ttsSaveVoiceProfile(refAudioPath, refText);
    set((state) => ({
      state: state.state ? { ...state.state, settings } : state.state,
      statusMessage: "Voice profile saved",
      error: null,
    }));
    void get().refresh().catch(() => undefined);
  },

  speak: async (text, channel, forceCpu) => {
    const result = await ttsSpeak(text, channel, forceCpu);
    set({ lastSpeak: result, statusMessage: result.spoken ? "Speech routed" : "Speech skipped", error: null });
    void get().refresh().catch(() => undefined);
    return result;
  },

  transcribe: async (fixture = "composer-mic", audioPath) => {
    const result = await ttsTranscribe(fixture, audioPath);
    set({ lastTranscription: result, statusMessage: "Speech transcribed", error: null });
    void get().refresh().catch(() => undefined);
    return result;
  },

  runVerificationProbe: async () => ttsRunProbe(),
}));
