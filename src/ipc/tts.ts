import { invoke } from "../diagnostics/transitionInstrumentation";

export const TTS_COMMANDS = {
  getState: "tts_get_state",
  setToggles: "tts_set_toggles",
  selectEngine: "tts_select_engine",
  connectCloudProvider: "tts_connect_cloud_provider",
  disconnectCloudProvider: "tts_disconnect_cloud_provider",
  runVoiceCloneCheck: "tts_run_voice_clone_check",
  generatePreview: "tts_generate_preview",
  saveVoiceProfile: "tts_save_voice_profile",
  speak: "tts_speak",
  transcribe: "tts_transcribe",
  runProbe: "tts_run_probe",
} as const;

export type TtsEngineId = "faster-qwen" | "orpheus" | "kokoro" | "elevenlabs" | "openai-tts";

export interface TtsProviderCard {
  id: TtsEngineId;
  label: string;
  kind: "local" | "cloud" | string;
  connected: boolean;
  enabled: boolean;
  selected: boolean;
  status: string;
  account?: string | null;
  voices: string[];
  allowsClone: boolean;
  requiresApiKey: boolean;
  recommendation: string;
  managedSidecar: boolean;
  sidecarLifecycle: string;
  installPath?: string | null;
  secretsReturnedToRenderer: boolean;
}

export interface TtsSettings {
  chatTtsEnabled: boolean;
  systemVoiceEnabled: boolean;
  selectedEngine: TtsEngineId;
  selectedVoice: string;
  speed: number;
  refAudioPath?: string | null;
  refText?: string | null;
  previewAudioPath?: string | null;
  voiceProfileSaved: boolean;
  lastSpokenText?: string | null;
  lastSpokenChannel?: string | null;
  lastAudioPath?: string | null;
  lastSttTranscript?: string | null;
  outputStreamOpenedBeforeGeneration: boolean;
  ttsRoute: string;
  updatedAt: string;
}

export interface TtsState {
  chunk: "T-29";
  dataRoot: string;
  settingsPath: string;
  voiceRoot: string;
  ffmpegAvailable: boolean;
  ffmpegPath?: string | null;
  hardwareRecommendation: string;
  recommendedEngine: TtsEngineId;
  inferenceSlotsSaturated: boolean;
  settings: TtsSettings;
  providers: TtsProviderCard[];
  managedSpawnCount: number;
  timestamp: string;
}

export interface TtsToggleRequest {
  chatTtsEnabled?: boolean;
  systemVoiceEnabled?: boolean;
}

export interface TtsCloudConnectRequest {
  provider: TtsEngineId;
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
}

export interface TtsVoiceCheckResult {
  passed: boolean;
  message: string;
  checksRun: string[];
  stoppedAt?: string | null;
  autoTrimmedToSeconds?: number | null;
  refText?: string | null;
}

export interface TtsPreviewResult {
  audioPath: string;
  durationSeconds: number;
  playedBeforeSave: boolean;
  reRecordAvailable: boolean;
  outputStreamOpenedBeforeGeneration: boolean;
}

export interface TtsSpeakResult {
  spoken: boolean;
  engine: TtsEngineId;
  route: string;
  audioPath: string;
  firstChunkStreamOpened: boolean;
  ffmpegAvailable: boolean;
  text: string;
}

export interface TtsTranscribeResult {
  text: string;
  engine: string;
  managedSidecar: boolean;
  replacesWebSpeechNoop: boolean;
}

export interface TtsProbeSummary {
  chunk: "T-29";
  dataRoot: string;
  chatTtsToggleWorks: boolean;
  systemVoiceToggleWorks: boolean;
  fasterQwenExistingInstallConnects: boolean;
  fasterQwenGuidedSetupManagedVenv: boolean;
  orpheusPresetVoiceWorks: boolean;
  kokoroPresetVoiceWorks: boolean;
  cloudProviderKeyring: boolean;
  cloudProviderRoutesTts: boolean;
  noCloudSecretOnDisk: boolean;
  noSecretReturnedToRenderer: boolean;
  voiceCloneChecksSequential: boolean;
  voiceCloneFailureMessages: string[];
  autoTranscriptionPopulatesRefText: boolean;
  previewBeforeCommit: boolean;
  reRecordWorks: boolean;
  cpuRouteWhenGpuSaturated: boolean;
  inferenceNeverLosesVram: boolean;
  sttReplacesWebSpeechNoop: boolean;
  noFirstChunkClipping: boolean;
  managedSidecarsBackendSpawn: boolean;
  whatsappOutputManifestReady: boolean;
  ffmpegDetectedFromT28: boolean;
  browserDomConfirmed: boolean;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevTtsJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, { cache: "no-store", ...init });
  if (!response.ok) throw new Error(`TTS fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

export async function ttsGetState(): Promise<TtsState> {
  if (hasTauriRuntime()) return invoke<TtsState>(TTS_COMMANDS.getState);
  return fetchDevTtsJson<TtsState>("/__codedweller/tts-state");
}

export async function ttsSetToggles(request: TtsToggleRequest): Promise<TtsSettings> {
  if (hasTauriRuntime()) return invoke<TtsSettings>(TTS_COMMANDS.setToggles, { request });
  return fetchDevTtsJson<TtsSettings>("/__codedweller/tts-toggles", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(request),
  });
}

export async function ttsSelectEngine(engine: TtsEngineId): Promise<TtsSettings> {
  if (hasTauriRuntime()) return invoke<TtsSettings>(TTS_COMMANDS.selectEngine, { request: { engine } });
  return fetchDevTtsJson<TtsSettings>("/__codedweller/tts-select-engine", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ engine }),
  });
}

export async function ttsConnectCloudProvider(request: TtsCloudConnectRequest): Promise<TtsProviderCard> {
  if (hasTauriRuntime()) return invoke<TtsProviderCard>(TTS_COMMANDS.connectCloudProvider, { request });
  return fetchDevTtsJson<TtsProviderCard>("/__codedweller/tts-connect", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(request),
  });
}

export async function ttsDisconnectCloudProvider(provider: TtsEngineId): Promise<TtsProviderCard> {
  if (hasTauriRuntime()) return invoke<TtsProviderCard>(TTS_COMMANDS.disconnectCloudProvider, { provider });
  return fetchDevTtsJson<TtsProviderCard>("/__codedweller/tts-disconnect", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ provider }),
  });
}

export async function ttsRunVoiceCloneCheck(input: TtsVoiceCheckInput): Promise<TtsVoiceCheckResult> {
  if (hasTauriRuntime()) return invoke<TtsVoiceCheckResult>(TTS_COMMANDS.runVoiceCloneCheck, { input });
  return fetchDevTtsJson<TtsVoiceCheckResult>("/__codedweller/tts-voice-check", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(input),
  });
}

export async function ttsGeneratePreview(text: string): Promise<TtsPreviewResult> {
  if (hasTauriRuntime()) return invoke<TtsPreviewResult>(TTS_COMMANDS.generatePreview, { request: { text } });
  return fetchDevTtsJson<TtsPreviewResult>("/__codedweller/tts-preview", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ text }),
  });
}

export async function ttsSaveVoiceProfile(refAudioPath: string, refText: string): Promise<TtsSettings> {
  if (hasTauriRuntime()) return invoke<TtsSettings>(TTS_COMMANDS.saveVoiceProfile, { request: { refAudioPath, refText } });
  return fetchDevTtsJson<TtsSettings>("/__codedweller/tts-save-voice", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ refAudioPath, refText }),
  });
}

export async function ttsSpeak(text: string, channel: "chat" | "system", forceCpu?: boolean): Promise<TtsSpeakResult> {
  if (hasTauriRuntime()) return invoke<TtsSpeakResult>(TTS_COMMANDS.speak, { request: { text, channel, forceCpu } });
  return fetchDevTtsJson<TtsSpeakResult>("/__codedweller/tts-speak", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ text, channel, forceCpu }),
  });
}

export async function ttsTranscribe(fixture = "composer-mic", audioPath?: string): Promise<TtsTranscribeResult> {
  if (hasTauriRuntime()) return invoke<TtsTranscribeResult>(TTS_COMMANDS.transcribe, { request: { fixture, audioPath } });
  return fetchDevTtsJson<TtsTranscribeResult>("/__codedweller/tts-transcribe", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ fixture, audioPath }),
  });
}

export async function ttsRunProbe(): Promise<TtsProbeSummary> {
  if (hasTauriRuntime()) return invoke<TtsProbeSummary>(TTS_COMMANDS.runProbe);
  return fetchDevTtsJson<TtsProbeSummary>("/__codedweller/tts-verification-state");
}
