import { useEffect, useState } from "react";
import { messagingRunProbe, type MessagingProbeSummary } from "../ipc/messaging";
import { useMessagingStore } from "../stores/messagingStore";

type MessagingView = "chat" | "settings" | "models";

interface MessagingBrowserSummary extends MessagingProbeSummary {
  browserDomConfirmed: boolean;
}

let probePromise: Promise<MessagingBrowserSummary> | null = null;

function waitForElement(selector: string, timeoutMs = 6000): Promise<HTMLElement> {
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

async function proveMessaging(setActiveView: (view: MessagingView) => void): Promise<MessagingBrowserSummary> {
  const summary = await messagingRunProbe();
  await useMessagingStore.getState().refresh().catch(() => undefined);

  setActiveView("settings");
  const settings = await waitForElement("[data-messaging-settings-section='true']");
  const settingsCards = [...document.querySelectorAll<HTMLElement>("[data-messaging-card]")];
  const settingsDom =
    settings.dataset.bridgeCount === "3" &&
    settings.dataset.sidecarLocalhost === "true" &&
    settings.dataset.rustOrchestrator === "true" &&
    settings.dataset.expandedWarning === "true" &&
    settingsCards.length === 3 &&
    settingsCards.some((card) => card.dataset.messagingCard === "whatsapp" && Boolean(card.dataset.whatsappQr)) &&
    settingsCards
      .filter((card) => card.dataset.messagingCard === "telegram" || card.dataset.messagingCard === "discord")
      .every((card) => Boolean(card.dataset.tokenKeyring) && card.dataset.tokenReturned === "false");

  setActiveView("models");
  await waitForElement("[data-model-control-center]");
  const integrationsTab = await waitForElement("[data-model-control-tab='Integrations']");
  integrationsTab.click();
  await useMessagingStore.getState().refresh().catch(() => undefined);
  const panel = await waitForElement("[data-messaging-panel='true']");
  const runtime = await waitForElement("[data-messaging-runtime-card='true']");
  const bridgeCards = [...document.querySelectorAll<HTMLElement>("[data-messaging-bridge-card]")];
  const bridgeDom =
    panel.dataset.messagingBridgeCount === "3" &&
    panel.dataset.messagingSidecarLocalhost === "true" &&
    panel.dataset.messagingRustOrchestrator === "true" &&
    panel.dataset.messagingLifecycle === "true" &&
    Boolean(runtime.textContent?.includes("Rust")) &&
    bridgeCards.length === 3 &&
    bridgeCards.every(
      (card) =>
        card.dataset.messagingConnected === "true" &&
        card.dataset.messagingManagedSidecar === "true" &&
        card.dataset.messagingSidecarLocalhost === "true" &&
        Boolean(card.dataset.messagingSecondaryState),
    );

  return {
    ...summary,
    browserDomConfirmed: settingsDom && bridgeDom,
  };
}

function runProbeOnce(setActiveView: (view: MessagingView) => void): Promise<MessagingBrowserSummary> {
  if (!probePromise) {
    probePromise = proveMessaging(setActiveView).catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

function passes(summary: MessagingBrowserSummary | null) {
  return Boolean(
    summary &&
      summary.whatsappQrPairingCompletes &&
      summary.whatsappLisaResponds &&
      summary.whatsappInboundVoiceTranscribed &&
      summary.whatsappOutboundVoicePtt &&
      summary.whatsappOutboundCodec === "opus" &&
      summary.whatsappOutboundSampleRateHz === 48000 &&
      summary.whatsappOutboundChannels === 1 &&
      summary.telegramConnectsKeyring &&
      summary.telegramTwoWayConversation &&
      summary.discordConnectsKeyring &&
      summary.discordTwoWayConversation &&
      summary.taskAssignmentFromAnyBridge &&
      summary.taskStatusCheckFromAnyBridge &&
      summary.pendingReviewPermissionGate &&
      summary.pendingReviewAutonomousGate &&
      summary.pendingReviewVerifiedFromPhone &&
      summary.pendingReviewRejectedFromPhone &&
      summary.proactiveNotificationAllBridges &&
      summary.allowlistDefaultsRegisteredOnly &&
      summary.allowlistExpansionWarning &&
      summary.bridgeCardsSecondaryState &&
      summary.managedNodeSidecarLocalhost &&
      summary.rustBackendOrchestrator &&
      summary.lifecycleTiedToApp &&
      summary.rejectsFileUploadsToKnowledge &&
      summary.rejectsSlashCommands &&
      summary.whatsappAuthUnderConfig &&
      summary.keyringNamespaceValidated &&
      summary.noSecretOnDisk &&
      summary.noSecretReturnedToRenderer &&
      summary.browserDomConfirmed,
  );
}

export function MessagingVerificationBadge({ setActiveView }: { setActiveView: (view: MessagingView) => void }) {
  const [summary, setSummary] = useState<MessagingBrowserSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    runProbeOnce(setActiveView)
      .then((next) => {
        if (!cancelled) setSummary(next);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Messaging probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const ok = passes(summary);

  return (
    <div
      data-verification-badge="T-30"
      data-status={ok ? "ok" : "error"}
      data-whatsapp-qr={summary?.whatsappQrPairingCompletes ?? false}
      data-whatsapp-text={summary?.whatsappLisaResponds ?? false}
      data-whatsapp-inbound-voice={summary?.whatsappInboundVoiceTranscribed ?? false}
      data-whatsapp-outbound-ptt={summary?.whatsappOutboundVoicePtt ?? false}
      data-whatsapp-codec={summary?.whatsappOutboundCodec ?? ""}
      data-whatsapp-rate={summary?.whatsappOutboundSampleRateHz ?? 0}
      data-whatsapp-channels={summary?.whatsappOutboundChannels ?? 0}
      data-telegram={Boolean(summary?.telegramConnectsKeyring && summary?.telegramTwoWayConversation)}
      data-discord={Boolean(summary?.discordConnectsKeyring && summary?.discordTwoWayConversation)}
      data-task-assign={summary?.taskAssignmentFromAnyBridge ?? false}
      data-task-status={summary?.taskStatusCheckFromAnyBridge ?? false}
      data-review-permission={summary?.pendingReviewPermissionGate ?? false}
      data-review-autonomous={summary?.pendingReviewAutonomousGate ?? false}
      data-review-verify={summary?.pendingReviewVerifiedFromPhone ?? false}
      data-review-reject={summary?.pendingReviewRejectedFromPhone ?? false}
      data-proactive={summary?.proactiveNotificationAllBridges ?? false}
      data-allowlist-default={summary?.allowlistDefaultsRegisteredOnly ?? false}
      data-allowlist-warning={summary?.allowlistExpansionWarning ?? false}
      data-card-state={summary?.bridgeCardsSecondaryState ?? false}
      data-sidecar={summary?.managedNodeSidecarLocalhost ?? false}
      data-rust-orchestrator={summary?.rustBackendOrchestrator ?? false}
      data-lifecycle={summary?.lifecycleTiedToApp ?? false}
      data-reject-file={summary?.rejectsFileUploadsToKnowledge ?? false}
      data-reject-slash={summary?.rejectsSlashCommands ?? false}
      data-auth-config={summary?.whatsappAuthUnderConfig ?? false}
      data-keyring={summary?.keyringNamespaceValidated ?? false}
      data-no-disk-secret={summary?.noSecretOnDisk ?? false}
      data-no-renderer-secret={summary?.noSecretReturnedToRenderer ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[2160px] z-[80] max-w-[980px] rounded-[8px] border border-[rgba(77,184,200,0.42)] bg-[rgba(8,16,28,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className={ok ? "text-[var(--status-green)]" : "text-[var(--status-red)]"}>Messaging</span>
      <span className="ml-2">{ok ? "verified" : error ?? "checking"}</span>
    </div>
  );
}
