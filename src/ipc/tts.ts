import { invoke } from "../diagnostics/transitionInstrumentation";

export const TTS_COMMANDS = {
  getState: "tts_get_state",
  setToggles: "tts_set_toggles",
  selectEngine: "tts_select_engine",
  connectCloudProvider: "tts_connect_cloud_provider",
  disconnectCloudProvider: "tts_disconnect_cloud_provider",
  runVoiceCloneCheck: "tts_run_voice_clone_check",
  importVoiceReference: "tts_import_voice_reference",
  generatePreview: "tts_generate_preview",
  saveVoiceProfile: "tts_save_voice_profile",
  speak: "tts_speak",
  transcribe: "tts_transcribe",
  installEngine: "tts_install_engine",
  streamBegin: "tts_stream_begin",
  streamFeed: "tts_stream_feed",
  streamEnd: "tts_stream_end",
  stop: "tts_stop",
} as const;

export type SttEngineId = "parakeet" | "gpt-realtime-2";
export type TtsEngineId = "kokoro" | "omnivoice" | "gpt-realtime-2";
export type VoiceEngineId = SttEngineId | TtsEngineId;
export type VoiceEngineGroup = "stt" | "tts";

/** Emitted by the backend while an engine install runs. */
export const VOICE_INSTALL_PROGRESS_EVENT = "voice-install:progress";

/**
 * Emitted once the speaker actually falls silent for a turn (sink drained, no
 * synthesis pending, chat stream ended). This is the real "audio finished"
 * signal that clears the speaking/stop UI — it replaces the old length-based
 * estimate, so the stop button tracks the audio tail instead of guessing.
 */
export const TTS_PLAYBACK_FINISHED_EVENT = "tts-playback-finished";

export interface TtsPlaybackFinishedPayload {
  generation: number;
}

export interface VoiceInstallProgress {
  engine: string;
  /** resolving | downloading | installing | unpacking | ready | failed */
  phase: string;
  downloadedBytes: number;
  totalBytes?: number | null;
  message?: string | null;
}

export interface TtsProviderCard {
  id: VoiceEngineId;
  group: VoiceEngineGroup;
  label: string;
  kind: "local" | "cloud" | string;
  connected: boolean;
  selected: boolean;
  /** ready | not-installed | needs-api-key | weights-pending */
  status: string;
  account?: string | null;
  voices: string[];
  allowsClone: boolean;
  requiresApiKey: boolean;
  recommendation: string;
  installPath?: string | null;
  downloadLabel?: string | null;
}

export interface TtsSettings {
  chatTtsEnabled: boolean;
  systemVoiceEnabled: boolean;
  selectedSttEngine: SttEngineId;
  selectedTtsEngine: TtsEngineId;
  selectedVoice: string;
  speed: number;
  sttAutoSend: boolean;
  refAudioPath?: string | null;
  refText?: string | null;
  voiceProfileSaved: boolean;
  lastSpokenText?: string | null;
  lastSttTranscript?: string | null;
  updatedAt: string;
}

export interface TtsState {
  dataRoot: string;
  settingsPath: string;
  voiceRoot: string;
  ffmpegAvailable: boolean;
  hardwareRecommendation: string;
  settings: TtsSettings;
  providers: TtsProviderCard[];
  lastSynthError?: string | null;
  synthStatus?: string | null;
  timestamp: string;
}

export interface TtsToggleRequest {
  chatTtsEnabled?: boolean;
  systemVoiceEnabled?: boolean;
  sttAutoSend?: boolean;
  speed?: number;
  selectedVoice?: string;
}

export interface TtsCloudConnectRequest {
  provider: VoiceEngineId;
  apiKey: string;
}

export interface TtsVoiceCheckInput {
  filename: string;
  durationSeconds: number;
  sampleRateHz: number;
  channels: number;
  bitDepth: number;
  activeSpeechRatio: number;
  peakDb: number;
  snrDb: number;
  /** Base64 PCM16 mono of the reference recording, for ref_text derivation. */
  audioBase64?: string;
}

export interface TtsVoiceCheckResult {
  passed: boolean;
  message: string;
  checksRun: string[];
  stoppedAt?: string | null;
  autoTrimmedToSeconds?: number | null;
  refText?: string | null;
}

export interface TtsSpeakResult {
  spoken: boolean;
  engine: TtsEngineId;
  chunks: number;
  text: string;
}

export interface TtsTranscribeResult {
  text: string;
  engine: string;
}

export interface TtsStreamStatus {
  active: boolean;
  chunksEnqueued: number;
}

export function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevTtsJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, { cache: "no-store", ...init });
  if (!response.ok) throw new Error(`TTS fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

function postDevTtsJson<T>(path: string, body: unknown): Promise<T> {
  return fetchDevTtsJson<T>(path, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
}

export async function ttsGetState(): Promise<TtsState> {
  if (hasTauriRuntime()) return invoke<TtsState>(TTS_COMMANDS.getState);
  return fetchDevTtsJson<TtsState>("/__codedweller/tts-state");
}

export async function ttsSetToggles(request: TtsToggleRequest): Promise<TtsSettings> {
  if (hasTauriRuntime()) return invoke<TtsSettings>(TTS_COMMANDS.setToggles, { request });
  return postDevTtsJson<TtsSettings>("/__codedweller/tts-toggles", request);
}

export async function ttsSelectEngine(engine: VoiceEngineId, group: VoiceEngineGroup): Promise<TtsSettings> {
  if (hasTauriRuntime()) return invoke<TtsSettings>(TTS_COMMANDS.selectEngine, { request: { engine, group } });
  return postDevTtsJson<TtsSettings>("/__codedweller/tts-select-engine", { engine, group });
}

export async function ttsConnectCloudProvider(request: TtsCloudConnectRequest): Promise<TtsProviderCard> {
  if (hasTauriRuntime()) return invoke<TtsProviderCard>(TTS_COMMANDS.connectCloudProvider, { request });
  return postDevTtsJson<TtsProviderCard>("/__codedweller/tts-connect", request);
}

export async function ttsDisconnectCloudProvider(provider: VoiceEngineId): Promise<TtsProviderCard> {
  if (hasTauriRuntime()) return invoke<TtsProviderCard>(TTS_COMMANDS.disconnectCloudProvider, { provider });
  return postDevTtsJson<TtsProviderCard>("/__codedweller/tts-disconnect", { provider });
}

export async function ttsRunVoiceCloneCheck(input: TtsVoiceCheckInput): Promise<TtsVoiceCheckResult> {
  if (hasTauriRuntime()) return invoke<TtsVoiceCheckResult>(TTS_COMMANDS.runVoiceCloneCheck, { input });
  return postDevTtsJson<TtsVoiceCheckResult>("/__codedweller/tts-voice-check", input);
}

export async function ttsImportVoiceReference(path: string): Promise<TtsVoiceCheckResult> {
  if (hasTauriRuntime()) return invoke<TtsVoiceCheckResult>(TTS_COMMANDS.importVoiceReference, { request: { path } });
  return postDevTtsJson<TtsVoiceCheckResult>("/__codedweller/tts-voice-reference", { path });
}

export async function ttsGeneratePreview(text: string): Promise<TtsSpeakResult> {
  if (hasTauriRuntime()) {
    return invoke<TtsSpeakResult>(TTS_COMMANDS.generatePreview, { request: { text, channel: "preview" } });
  }
  return postDevTtsJson<TtsSpeakResult>("/__codedweller/tts-preview", { text });
}

export async function ttsSaveVoiceProfile(refAudioPath: string, refText: string): Promise<TtsSettings> {
  if (hasTauriRuntime()) return invoke<TtsSettings>(TTS_COMMANDS.saveVoiceProfile, { request: { refAudioPath, refText } });
  return postDevTtsJson<TtsSettings>("/__codedweller/tts-save-voice", { refAudioPath, refText });
}

export async function ttsSpeak(text: string, channel: "chat" | "system"): Promise<TtsSpeakResult> {
  if (hasTauriRuntime()) return invoke<TtsSpeakResult>(TTS_COMMANDS.speak, { request: { text, channel } });
  return postDevTtsJson<TtsSpeakResult>("/__codedweller/tts-speak", { text, channel });
}

export async function ttsTranscribe(audioBase64: string, sampleRate = 16000): Promise<TtsTranscribeResult> {
  if (hasTauriRuntime()) {
    return invoke<TtsTranscribeResult>(TTS_COMMANDS.transcribe, { request: { audioBase64, sampleRate } });
  }
  return postDevTtsJson<TtsTranscribeResult>("/__codedweller/tts-transcribe", { sampleRate });
}

export async function ttsInstallEngine(engine: VoiceEngineId): Promise<void> {
  if (hasTauriRuntime()) return invoke<void>(TTS_COMMANDS.installEngine, { request: { engine } });
  await postDevTtsJson<unknown>("/__codedweller/tts-install", { engine });
}

export async function ttsStreamBegin(): Promise<TtsStreamStatus> {
  if (hasTauriRuntime()) return invoke<TtsStreamStatus>(TTS_COMMANDS.streamBegin);
  return postDevTtsJson<TtsStreamStatus>("/__codedweller/tts-stream", { op: "begin" });
}

export async function ttsStreamFeed(delta: string): Promise<TtsStreamStatus> {
  if (hasTauriRuntime()) return invoke<TtsStreamStatus>(TTS_COMMANDS.streamFeed, { request: { delta } });
  return postDevTtsJson<TtsStreamStatus>("/__codedweller/tts-stream", { op: "feed", delta });
}

export async function ttsStreamEnd(): Promise<TtsStreamStatus> {
  if (hasTauriRuntime()) return invoke<TtsStreamStatus>(TTS_COMMANDS.streamEnd);
  return postDevTtsJson<TtsStreamStatus>("/__codedweller/tts-stream", { op: "end" });
}

export async function ttsStop(): Promise<void> {
  if (hasTauriRuntime()) return invoke<void>(TTS_COMMANDS.stop);
  await postDevTtsJson<unknown>("/__codedweller/tts-stream", { op: "stop" });
}
