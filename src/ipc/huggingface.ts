import { invoke } from "@tauri-apps/api/core";

export interface HuggingFaceAccountState {
  connected: boolean;
  stored: boolean;
  username: string | null;
  error: string | null;
}

export type HuggingFaceRepoAccess = "public" | "authorized" | "connect_required" | "approval_required";

export const getHuggingFaceState = () => invoke<HuggingFaceAccountState>("huggingface_get_state");
export const connectHuggingFace = (accessToken: string) => invoke<HuggingFaceAccountState>("huggingface_connect", { accessToken });
export const disconnectHuggingFace = () => invoke<HuggingFaceAccountState>("huggingface_disconnect");
export const checkHuggingFaceRepoAccess = (hfRepo: string) => invoke<HuggingFaceRepoAccess>("huggingface_repo_access", { hfRepo });

export function openHuggingFaceIntegration() {
  window.dispatchEvent(new CustomEvent("codedweller:model-control-tab", {
    detail: { tab: "Integrations", integrationSection: "model-repositories" },
  }));
}
