import { useState, useCallback, useEffect } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  ttsGetState,
  ttsSetToggles,
  ttsSelectEngine,
  ttsConnectCloudProvider,
  ttsDisconnectCloudProvider,
  ttsRunVoiceCloneCheck,
  ttsImportVoiceReference,
  ttsGeneratePreview,
  ttsSaveVoiceProfile,
  ttsSpeak,
  ttsTranscribe,
  ttsInstallEngine,
  ttsStop,
  VOICE_INSTALL_PROGRESS_EVENT,
  type VoiceEngineId,
  type VoiceEngineGroup,
  type VoiceInstallProgress,
  type TtsToggleRequest,
  type TtsVoiceCheckInput,
  type TtsState,
  type TtsProviderCard,
  type TtsVoiceCheckResult,
  type TtsSpeakResult,
  type TtsTranscribeResult
} from "../ipc/tts";

const TTS_REFRESH_STALE_MS = 30_000;

function replaceProvider(providers: TtsProviderCard[], next: TtsProviderCard) {
  return providers.map((provider) =>
    provider.id === next.id && provider.group === next.group ? next : provider
  );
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
let previewStatusTimer: number | null = null;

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
  if (previewStatusTimer) window.clearInterval(previewStatusTimer);
  previewStatusTimer = null;
}

export function useTts() {
  const [state, setState] = useState<TtsState | null>(cachedState);
  const [providers, setProviders] = useState<TtsProviderCard[]>(cachedState?.providers ?? []);
  const [installProgress, setInstallProgress] = useState<Record<string, VoiceInstallProgress>>({});
  const [lastVoiceCheck, setLastVoiceCheck] = useState<TtsVoiceCheckResult | null>(null);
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
      setError(s.lastSynthError ?? null);
      if (s.synthStatus && !s.lastSynthError) setStatusMessage(s.synthStatus);
      return s;
    } catch (e) {
      setIsLoading(false);
      setIsRefreshing(false);
      setError(errorMessage(e));
      return null;
    }
  }, []);

  // Install progress streams from the backend; terminal phases refresh the
  // card list so "not-installed" flips to "ready" without a manual reload.
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listen<VoiceInstallProgress>(VOICE_INSTALL_PROGRESS_EVENT, (event) => {
      const progress = event.payload;
      setInstallProgress((prev) => ({ ...prev, [progress.engine]: progress }));
      if (progress.phase === "ready") {
        setStatusMessage(`${progress.engine} installed.`);
        setError(null);
        void refresh({ force: true });
      } else if (progress.phase === "failed") {
        setStatusMessage(null);
        void refresh({ force: true });
      }
    }).then((dispose) => {
      if (disposed) dispose();
      else unlisten = dispose;
    }).catch(() => {
      // Dev-server fallback has no event bridge; installs just refresh on poll.
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [refresh]);

  const setToggles = useCallback(async (request: TtsToggleRequest, message: string) => {
    try {
      const settings = await ttsSetToggles(request);
      updateCachedState((prev) => ({ ...prev, settings }));
      setState((prev) => prev ? { ...prev, settings } : prev);
      setStatusMessage(message);
      setError(null);
      void refresh({ force: true });
    } catch (e) {
      setError(errorMessage(e));
      throw e;
    }
  }, [refresh]);

  const setChatTts = useCallback(
    (enabled: boolean) => setToggles({ chatTtsEnabled: enabled }, `Chat TTS ${enabled ? "enabled" : "disabled"}`),
    [setToggles]
  );

  const setSystemVoice = useCallback(
    (enabled: boolean) => setToggles({ systemVoiceEnabled: enabled }, `System voice ${enabled ? "enabled" : "disabled"}`),
    [setToggles]
  );

  const setSttAutoSend = useCallback(
    (enabled: boolean) => setToggles({ sttAutoSend: enabled }, `Auto-send after transcription ${enabled ? "on" : "off"}`),
    [setToggles]
  );

  const setVoice = useCallback(
    (voice: string) => setToggles({ selectedVoice: voice }, `Voice set to ${voice}`),
    [setToggles]
  );

  const setSpeed = useCallback(
    (speed: number) => setToggles({ speed }, `Speech speed ${speed.toFixed(2)}×`),
    [setToggles]
  );

  const selectEngine = useCallback(async (engine: VoiceEngineId, group: VoiceEngineGroup) => {
    try {
      const settings = await ttsSelectEngine(engine, group);
      updateCachedState((prev) => ({ ...prev, settings }));
      setState((prev) => prev ? { ...prev, settings } : prev);
      setStatusMessage(`${engine} selected for ${group.toUpperCase()}`);
      setError(null);
      void refresh({ force: true });
    } catch (e) {
      setError(errorMessage(e));
      throw e;
    }
  }, [refresh]);

  const installEngine = useCallback(async (engine: VoiceEngineId) => {
    try {
      setStatusMessage(`Installing ${engine}…`);
      setError(null);
      setInstallProgress((prev) => ({
        ...prev,
        [engine]: { engine, phase: "resolving", downloadedBytes: 0, message: "Starting install…" }
      }));
      await ttsInstallEngine(engine);
    } catch (e) {
      setInstallProgress((prev) => {
        const next = { ...prev };
        delete next[engine];
        return next;
      });
      setError(errorMessage(e));
      throw e;
    }
  }, []);

  const connectCloud = useCallback(async (provider: VoiceEngineId, apiKey: string) => {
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

  const disconnectCloud = useCallback(async (provider: VoiceEngineId) => {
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
    try {
      const result = await ttsGeneratePreview(text);
      setLastSpeak(result);
      setStatusMessage(result.spoken ? "Preview queued" : "Preview failed to queue");
      setError(null);
      if (previewStatusTimer) window.clearInterval(previewStatusTimer);
      const startedAt = Date.now();
      previewStatusTimer = window.setInterval(() => {
        void refresh({ force: true }).then((next) => {
          if (!next) return;
          const terminal =
            Boolean(next.lastSynthError) ||
            Boolean(next.synthStatus?.toLowerCase().startsWith("finished"));
          if (terminal || Date.now() - startedAt > 120_000) {
            if (previewStatusTimer) window.clearInterval(previewStatusTimer);
            previewStatusTimer = null;
          }
        });
      }, 1500);
      return result;
    } catch (e) {
      setError(errorMessage(e));
      throw e;
    }
  }, [refresh]);

  const importVoiceReference = useCallback(async (path: string) => {
    try {
      const result = await ttsImportVoiceReference(path);
      setLastVoiceCheck(result);
      setStatusMessage(result.message);
      setError(null);
      await refresh({ force: true });
      return result;
    } catch (e) {
      setError(errorMessage(e));
      throw e;
    }
  }, [refresh]);

  const saveVoice = useCallback(async (refAudioPath: string, refText: string) => {
    const settings = await ttsSaveVoiceProfile(refAudioPath, refText);
    updateCachedState((prev) => ({ ...prev, settings }));
    setState((prev) => prev ? { ...prev, settings } : prev);
    setStatusMessage("Voice profile saved");
    setError(null);
    void refresh({ force: true });
  }, [refresh]);

  const speak = useCallback(async (text: string, channel: "chat" | "system") => {
    const result = await ttsSpeak(text, channel);
    setLastSpeak(result);
    setStatusMessage(result.spoken ? "Speech queued" : "Speech skipped");
    setError(null);
    return result;
  }, []);

  const stopSpeech = useCallback(async () => {
    await ttsStop();
    setStatusMessage("Speech stopped");
  }, []);

  const transcribe = useCallback(async (audioBase64: string, sampleRate = 16000) => {
    const result = await ttsTranscribe(audioBase64, sampleRate);
    setLastTranscription(result);
    setStatusMessage("Speech transcribed");
    setError(null);
    return result;
  }, []);

  const sttProviders = providers.filter((provider) => provider.group === "stt");
  const ttsProviders = providers.filter((provider) => provider.group === "tts");

  return {
    state,
    providers,
    sttProviders,
    ttsProviders,
    installProgress,
    lastVoiceCheck,
    lastSpeak,
    lastTranscription,
    statusMessage,
    error,
    isLoading,
    isRefreshing,
    refresh,
    setChatTts,
    setSystemVoice,
    setSttAutoSend,
    setVoice,
    setSpeed,
    selectEngine,
    installEngine,
    connectCloud,
    disconnectCloud,
    runVoiceCheck,
    importVoiceReference,
    preview,
    saveVoice,
    speak,
    stopSpeech,
    transcribe
  };
}
