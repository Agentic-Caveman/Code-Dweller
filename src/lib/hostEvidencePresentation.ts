/** Host diagnostics are audit records, not assistant output. Keep their
 * provenance in the stored message while presenting one plain-language notice
 * in chat instead of repeating the host/runtime disclaimer. */
export function hostEvidencePresentation(content: string): { title: string; body: string } {
  const pulsePrefix = "Pulse model attempt failed: ";
  if (content.startsWith(pulsePrefix)) {
    const reason = content.slice(pulsePrefix.length)
      .replace(" No assistant answer was committed.", "")
      .replace(/^provider quota or payment limit exhausted/, "provider credits or quota exhausted");
    return { title: "Model attempt failed", body: reason.charAt(0).toUpperCase() + reason.slice(1) };
  }
  if (content === "Pulse model attempt cancelled. No assistant answer was committed.") {
    return { title: "Pulse model cancelled", body: "The model attempt was cancelled." };
  }
  return { title: "Host notice", body: content };
}
