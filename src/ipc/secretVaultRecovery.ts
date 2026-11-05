import { invoke } from "../diagnostics/transitionInstrumentation";

export interface SecretVaultRecoveryStatus {
  indexUntrusted: boolean;
  indexFingerprint: string | null;
  encryptedStorePresent: boolean;
}

export interface SecretVaultRecoveryReceipt {
  recoveredHandles: number;
  verifiedFromEncryptedStore: boolean;
  evidenceDirectory: string;
}

export function secretVaultRecoveryStatus(): Promise<SecretVaultRecoveryStatus> {
  return invoke<SecretVaultRecoveryStatus>("secret_vault_recovery_status");
}

export function secretVaultRecoverIndex(
  expectedIndexFingerprint: string,
  allowUnverified: boolean,
): Promise<SecretVaultRecoveryReceipt> {
  return invoke<SecretVaultRecoveryReceipt>("secret_vault_recover_index", {
    expectedIndexFingerprint,
    allowUnverified,
  });
}
