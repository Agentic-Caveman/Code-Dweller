import { useEffect, useState } from "react";
import { messagingGetState, messagingSetOperator, type MessagingBridgeId, type MessagingOperatorGrant } from "../../ipc/messaging";
import { describeError } from "../../lib/describeError";

/** Installation-wide program approval remains separate from conversation access. */
export function BridgeOperatorSettings() {
  const [operators, setOperators] = useState<MessagingOperatorGrant[]>([]);
  const [bridge, setBridge] = useState<MessagingBridgeId>("whatsapp");
  const [sender, setSender] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => { void messagingGetState().then(state => setOperators(state.operators ?? [])).catch(e => setError(describeError(e))); }, []);
  async function update(grant: MessagingOperatorGrant, enabled: boolean) {
    setBusy(true); setError(null);
    try { setOperators(await messagingSetOperator(grant, enabled)); }
    catch (e) { setError(describeError(e)); }
    finally { setBusy(false); }
  }
  const inputClass = "mt-1 block h-9 rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.5)] px-2 py-1 text-ui text-[var(--text-primary)] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)]";
  return <section className="mt-4 border-t border-[var(--border)] pt-4 text-ui text-[var(--text-secondary)]" data-bridge-operator-settings>
    <h3 className="m-0 text-subhead text-[var(--text-primary)]">Program approvals (optional)</h3>
    <p className="max-w-[76ch] leading-5">Let a trusted sender approve or permanently block programs from messaging. This affects every Code Dweller conversation. You can leave this off and handle approvals on your computer.</p>
    <div className="flex max-w-[600px] flex-wrap items-end gap-2">
      <label>Service<select aria-label="Program approval service" className={inputClass} value={bridge} disabled={busy} onChange={e => setBridge(e.currentTarget.value as MessagingBridgeId)}>
        <option value="whatsapp">WhatsApp</option><option value="telegram">Telegram</option><option value="discord">Discord</option>
      </select></label>
      <label className="min-w-0 basis-48 flex-1">{bridge === "whatsapp" ? "Sender’s phone number" : "Sender’s user ID"}
        <input aria-label={bridge === "whatsapp" ? "Sender’s phone number" : "Sender’s user ID"} className={inputClass + " w-full"} inputMode="numeric" placeholder={bridge === "whatsapp" ? "Country code and number, digits only" : "Numeric user ID"} value={sender} disabled={busy} onChange={e => setSender(e.currentTarget.value)} />
      </label>
      <button type="button" className={inputClass + " w-auto max-w-full shrink-0 whitespace-normal"} disabled={busy || !/^\d+$/.test(sender)} onClick={() => void update({ bridge, senderId: sender, approvePrograms: true }, true)}>{busy ? "Saving…" : "Allow program approvals"}</button>
    </div>
    <p className="text-ui">The sender must also be in the service’s Allowed senders list above.</p>
    {error && <p role="alert" className="text-[var(--status-red)]">{error}</p>}
    <ul className="pl-4">{operators.filter(grant => grant.approvePrograms).map(grant => <li key={`${grant.bridge}:${grant.senderId}`} className="mt-2 flex flex-wrap items-center gap-2">
      {grant.bridge === "whatsapp" ? "WhatsApp" : grant.bridge === "telegram" ? "Telegram" : "Discord"}: {grant.senderId}
      <button type="button" className={inputClass + " w-auto"} disabled={busy} onClick={() => void update(grant, false)}>Remove permission</button>
    </li>)}</ul>
  </section>;
}
