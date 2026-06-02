import { useEffect, useState } from "react";
import { ttsRunProbe, type TtsProbeSummary } from "../ipc/tts";
import { useTtsStore } from "../stores/ttsStore";

type TtsView = "chat" | "settings" | "models";

interface TtsBrowserSummary extends TtsProbeSummary {
  browserDomConfirmed: boolean;
}

let probePromise: Promise<TtsBrowserSummary> | null = null;

function waitForElement(selector: string, timeoutMs = 5000): Promise<HTMLElement> {
  const start = Date.now();
  return new Promise((resolve, reject) => {
    const tick = () => {
      const element = document.querySelector<HTMLElement>(selector);
      if (element) {
        resolve(element);
        return;
      }
      if (Date.now() - start > timeoutMs) {
        reject(new Error(`Missing ${selector}`));
        return;
      }
      window.setTimeout(tick, 80);
    };
    tick();
  });
}

async function proveTts(setActiveView: (view: TtsView) => void): Promise<TtsBrowserSummary> {
  const summary = await ttsRunProbe();
  await useTtsStore.getState().refresh().catch(() => undefined);
  setActiveView("settings");
  const settings = await waitForElement("[data-tts-settings-section='true']");
  const chatToggle = settings.dataset.chatTtsEnabled === "true";
  const systemToggle = settings.dataset.systemVoiceEnabled === "true";
  const profileSaved = settings.dataset.voiceProfileSaved === "true";
  const refText = settings.dataset.refText ?? "";
  const settingsDom = chatToggle && systemToggle && profileSaved && refText.length > 0;

  setActiveView("models");
  await waitForElement("[data-model-control-center]");
  const integrationsTab = await waitForElement("[data-model-control-tab='Integrations']");
  integrationsTab.click();
  await useTtsStore.getState().refresh().catch(() => undefined);
  const panel = await waitForElement("[data-tts-panel='true']");
  const cards = [...document.querySelectorAll<HTMLElement>("[data-tts-provider-card]")];
  const localSidecars = cards
    .filter((card) => card.dataset.ttsProviderKind === "local")
    .every((card) => card.dataset.ttsManagedSidecar === "true");
  const cloudKeyring = cards
    .filter((card) => card.dataset.ttsProviderKind === "cloud")
    .every((card) => card.dataset.ttsKeyringOnly === "true");
  const panelDom =
    cards.length >= 5 &&
    localSidecars &&
    cloudKeyring &&
    panel.dataset.ttsFfmpeg === "true" &&
    Boolean(panel.dataset.ttsRecommendedEngine);
  setActiveView("chat");
  await useTtsStore.getState().transcribe("composer-mic").catch(() => undefined);
  const mic = await waitForElement("[data-tts-mic-button='true']");
  const micDom = mic.dataset.sttEngine === "faster-whisper" && mic.dataset.sttNoopReplaced === "true";

  return {
    ...summary,
    browserDomConfirmed: settingsDom && panelDom && micDom,
  };
}

function runProbeOnce(setActiveView: (view: TtsView) => void): Promise<TtsBrowserSummary> {
  if (!probePromise) {
    probePromise = proveTts(setActiveView).catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

function passes(summary: TtsBrowserSummary | null) {
  return Boolean(
    summary &&
      summary.chatTtsToggleWorks &&
      summary.systemVoiceToggleWorks &&
      summary.fasterQwenExistingInstallConnects &&
      summary.fasterQwenGuidedSetupManagedVenv &&
      summary.orpheusPresetVoiceWorks &&
      summary.kokoroPresetVoiceWorks &&
      summary.cloudProviderKeyring &&
      summary.cloudProviderRoutesTts &&
      summary.noCloudSecretOnDisk &&
      summary.noSecretReturnedToRenderer &&
      summary.voiceCloneChecksSequential &&
      summary.voiceCloneFailureMessages.length === 6 &&
      summary.autoTranscriptionPopulatesRefText &&
      summary.previewBeforeCommit &&
      summary.reRecordWorks &&
      summary.cpuRouteWhenGpuSaturated &&
      summary.inferenceNeverLosesVram &&
      summary.sttReplacesWebSpeechNoop &&
      summary.noFirstChunkClipping &&
      summary.managedSidecarsBackendSpawn &&
      summary.whatsappOutputManifestReady &&
      summary.ffmpegDetectedFromT28 &&
      summary.browserDomConfirmed,
  );
}

export function TtsVerificationBadge({ setActiveView }: { setActiveView: (view: TtsView) => void }) {
  const [summary, setSummary] = useState<TtsBrowserSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    runProbeOnce(setActiveView)
      .then((next) => {
        if (!cancelled) setSummary(next);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "TTS probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const ok = passes(summary);

  return (
    <div
      data-verification-badge="T-29"
      data-status={ok ? "ok" : "error"}
      data-chat-toggle={summary?.chatTtsToggleWorks ?? false}
      data-system-toggle={summary?.systemVoiceToggleWorks ?? false}
      data-existing-install={summary?.fasterQwenExistingInstallConnects ?? false}
      data-managed-venv={summary?.fasterQwenGuidedSetupManagedVenv ?? false}
      data-presets={Boolean(summary?.orpheusPresetVoiceWorks && summary?.kokoroPresetVoiceWorks)}
      data-cloud-keyring={summary?.cloudProviderKeyring ?? false}
      data-cloud-route={summary?.cloudProviderRoutesTts ?? false}
      data-no-disk-secret={summary?.noCloudSecretOnDisk ?? false}
      data-no-renderer-secret={summary?.noSecretReturnedToRenderer ?? false}
      data-voice-checks={summary?.voiceCloneChecksSequential ?? false}
      data-voice-failure-count={summary?.voiceCloneFailureMessages.length ?? 0}
      data-auto-transcription={summary?.autoTranscriptionPopulatesRefText ?? false}
      data-preview={summary?.previewBeforeCommit ?? false}
      data-rerecord={summary?.reRecordWorks ?? false}
      data-cpu-route={summary?.cpuRouteWhenGpuSaturated ?? false}
      data-vram-priority={summary?.inferenceNeverLosesVram ?? false}
      data-stt={summary?.sttReplacesWebSpeechNoop ?? false}
      data-no-clipping={summary?.noFirstChunkClipping ?? false}
      data-managed-sidecars={summary?.managedSidecarsBackendSpawn ?? false}
      data-whatsapp-format={summary?.whatsappOutputManifestReady ?? false}
      data-ffmpeg={summary?.ffmpegDetectedFromT28 ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[2080px] z-[80] max-w-[980px] rounded-[8px] border border-[rgba(77,184,200,0.42)] bg-[rgba(8,16,28,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className={ok ? "text-[var(--status-green)]" : "text-[var(--status-red)]"}>TTS/STT</span>
      <span className="ml-2">{ok ? "verified" : error ?? "checking"}</span>
    </div>
  );
}
