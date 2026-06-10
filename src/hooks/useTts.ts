import { useState, useCallback } from "react";
import {
  ttsGetState,
  ttsSetToggles,
  ttsSelectEngine,
  ttsConnectCloudProvider,
  ttsDisconnectCloudProvider,
  ttsRunVoiceCloneCheck,
  ttsGeneratePreview,
  ttsSaveVoiceProfile,
  ttsSpeak,
  ttsTranscribe,
  type TtsEngineId,
  type TtsVoiceCheckInput,
  type TtsState,
  type TtsProviderCard,
  type TtsVoiceCheckResult,
  type TtsPreviewResult,
  type TtsSpeakResult,
  type TtsTranscribeResult
} from "../ipc/tts";

const TTS_REFRESH_STALE_MS = 30_000;

function replaceProvider(providers: TtsProviderCard[], next: TtsProviderCard) {
  return providers.map((provider) => (provider.id === next.id ? next : provider));
}

function errorMessage(error: unknown) {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) return String((error as { message?: unknown }).message);
  return "TTS command failed.";
}

let refreshInFlight: Promise<TtsState> | null = null;
// Last resolved state cached at module scope so re-mounting the Integrations tab
// paints the previous engine list immediately instead of flashing empty while the
// backend status call resolves (the "3 then 5 after lag" symptom).
let cachedState: TtsState | null = null;
let lastRefreshAt = 0;

export function refreshTtsState(options?: { force?: boolean }): Promise<TtsState> {
  if (!options?.force && cachedState && Date.now() - lastRefreshAt < TTS_REFRESH_STALE_MS) {
    return Promise.resolve(cachedState);
  }

  if (!refreshInFlight) {
    refreshInFlight = ttsGetState()
      .then((next) => {
        cachedState = next;
        lastRefreshAt = Date.now();
        return next;
      })
      .finally(() => {
        refreshInFlight = null;
      });
  }
  return refreshInFlight;
}

function updateCachedState(updater: (state: TtsState) => TtsState) {
  if (!cachedState) return;
  cachedState = updater(cachedState);
}

export function __resetTtsCacheForTests() {
  refreshInFlight = null;
  cachedState = null;
  lastRefreshAt = 0;
}

export function useTts() {
  const [state, setState] = useState<TtsState | null>(cachedState);
  const [providers, setProviders] = useState<TtsProviderCard[]>(cachedState?.providers ?? []);
  const [lastVoiceCheck, setLastVoiceCheck] = useState<TtsVoiceCheckResult | null>(null);
  const [lastPreview, setLastPreview] = useState<TtsPreviewResult | null>(null);
  const [lastSpeak, setLastSpeak] = useState<TtsSpeakResult | null>(null);
  const [lastTranscription, setLastTranscription] = useState<TtsTranscribeResult | null>(null);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [isLoading, setIsLoading] = useState(!cachedState);
  const [isRefreshing, setIsRefreshing] = useState(false);

  const refresh = useCallback(async (options?: { force?: boolean }) => {
    const hasCachedState = Boolean(cachedState);
    setIsLoading(!hasCachedState);
    setIsRefreshing(hasCachedState);
    try {
      const s = await refreshTtsState(options);
      setState(s);
      setProviders(s.providers);
      setIsLoading(false);
      setIsRefreshing(false);
      setError(null);
      return s;
    } catch (e) {
      setIsLoading(false);
      setIsRefreshing(false);
      setError(errorMessage(e));
      return null;
    }
  }, []);

  const setChatTts = useCallback(async (enabled: boolean) => {
    try {
      const settings = await ttsSetToggles({ chatTtsEnabled: enabled });
      updateCachedState((prev) => ({ ...prev, settings }));
      setState((prev) => prev ? { ...prev, settings } : prev);
      setStatusMessage(`Chat TTS ${enabled ? "enabled" : "disabled"}`);
      setError(null);
      void refresh({ force: true });
    } catch (e) {
      setError(errorMessage(e));
      throw e;
    }
  }, [refresh]);

  const setSystemVoice = useCallback(async (enabled: boolean) => {
    try {
      const settings = await ttsSetToggles({ systemVoiceEnabled: enabled });
      updateCachedState((prev) => ({ ...prev, settings }));
      setState((prev) => prev ? { ...prev, settings } : prev);
      setStatusMessage(`System voice ${enabled ? "enabled" : "disabled"}`);
      setError(null);
      void refresh({ force: true });
    } catch (e) {
      setError(errorMessage(e));
      throw e;
    }
  }, [refresh]);

  const selectEngine = useCallback(async (engine: TtsEngineId) => {
    try {
      const settings = await ttsSelectEngine(engine);
      updateCachedState((prev) => ({ ...prev, settings }));
      setState((prev) => prev ? { ...prev, settings } : prev);
      setStatusMessage(`${engine} selected`);
      setError(null);
      void refresh({ force: true });
    } catch (e) {
      setError(errorMessage(e));
      throw e;
    }
  }, [refresh]);

  const connectCloud = useCallback(async (provider: TtsEngineId, apiKey: string) => {
    try {
      const next = await ttsConnectCloudProvider({ provider, apiKey });
      updateCachedState((prev) => ({ ...prev, providers: replaceProvider(prev.providers, next) }));
      setProviders((prev) => replaceProvider(prev, next));
      setStatusMessage(`${next.label} connected`);
      setError(null);
      void refresh({ force: true });
    } catch (e) {
      setError(errorMessage(e));
      throw e;
    }
  }, [refresh]);

  const disconnectCloud = useCallback(async (provider: TtsEngineId) => {
    try {
      const next = await ttsDisconnectCloudProvider(provider);
      updateCachedState((prev) => ({ ...prev, providers: replaceProvider(prev.providers, next) }));
      setProviders((prev) => replaceProvider(prev, next));
      setStatusMessage(`${next.label} disconnected`);
      setError(null);
      void refresh({ force: true });
    } catch (e) {
      setError(errorMessage(e));
      throw e;
    }
  }, [refresh]);

  const runVoiceCheck = useCallback(async (input: TtsVoiceCheckInput) => {
    const result = await ttsRunVoiceCloneCheck(input);
    setLastVoiceCheck(result);
    setStatusMessage(result.message);
    setError(null);
    void refresh({ force: true });
    return result;
  }, [refresh]);

  const preview = useCallback(async (text: string) => {
    const result = await ttsGeneratePreview(text);
    setLastPreview(result);
    setStatusMessage("Preview generated");
    setError(null);
    void refresh({ force: true });
    return result;
  }, [refresh]);

  const saveVoice = useCallback(async (refAudioPath: string, refText: string) => {
    const settings = await ttsSaveVoiceProfile(refAudioPath, refText);
    updateCachedState((prev) => ({ ...prev, settings }));
    setState((prev) => prev ? { ...prev, settings } : prev);
    setStatusMessage("Voice profile saved");
    setError(null);
    void refresh({ force: true });
  }, [refresh]);

  const speak = useCallback(async (text: string, channel: "chat" | "system", forceCpu?: boolean) => {
    const result = await ttsSpeak(text, channel, forceCpu);
    setLastSpeak(result);
    setStatusMessage(result.spoken ? "Speech routed" : "Speech skipped");
    setError(null);
    void refresh({ force: true });
    return result;
  }, [refresh]);

  const transcribe = useCallback(async (fixture = "composer-mic", audioPath?: string) => {
    const result = await ttsTranscribe(fixture, audioPath);
    setLastTranscription(result);
    setStatusMessage("Speech transcribed");
    setError(null);
    void refresh({ force: true });
    return result;
  }, [refresh]);

  return {
    state,
    providers,
    lastVoiceCheck,
    lastPreview,
    lastSpeak,
    lastTranscription,
    statusMessage,
    error,
    isLoading,
    isRefreshing,
    refresh,
    setChatTts,
    setSystemVoice,
    selectEngine,
    connectCloud,
    disconnectCloud,
    runVoiceCheck,
    preview,
    saveVoice,
    speak,
    transcribe
  };
}
