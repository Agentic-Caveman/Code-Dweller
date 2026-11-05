import { useEffect, useState } from "react";
import { messagingGetState, messagingSetOperator, type MessagingBridgeId, type MessagingOperatorGrant } from "../../ipc/messaging";
import { describeError } from "../../lib/describeError";

/** Desktop owner grants remote control separately from the sender allowlist. */
export function BridgeOperatorSettings() {
  const [operators, setOperators] = useState<MessagingOperatorGrant[]>([]);
  const [bridge, setBridge] = useState<MessagingBridgeId>("whatsapp");
  const [sender, setSender] = useState("");
  const [sessions, setSessions] = useState("");
  const [allSessions, setAllSessions] = useState(false);
  const [programs, setPrograms] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => { void messagingGetState().then(state => setOperators(state.operators ?? [])).catch(e => setError(describeError(e))); }, []);
  async function update(grant: MessagingOperatorGrant, enabled: boolean) {
    setBusy(true); setError(null);
    try { setOperators(await messagingSetOperator(grant, enabled)); }
    catch (e) { setError(describeError(e)); }
    finally { setBusy(false); }
  }
  const inputClass = "rounded-panel border border-[var(--border)] bg-[rgba(28,28,32,0.5)] px-2 py-1 text-ui text-[var(--text-primary)]";
  return <section className="mt-4 border-t border-[var(--border)] pt-4 text-ui text-[var(--text-secondary)]" data-bridge-operator-settings>
    <h3 className="m-0 text-subhead text-[var(--text-primary)]">Remote operators</h3>
    <p>An allowed sender can chat in their private session. Grant session access here to let a trusted human select existing sessions with /sessions and /session use. Add them to the bridge allowlist separately.</p>
    <div className="flex flex-wrap items-center gap-2">
      <select aria-label="Operator messaging service" className={inputClass} value={bridge} disabled={busy} onChange={e => setBridge(e.currentTarget.value as MessagingBridgeId)}>
        <option value="whatsapp">WhatsApp</option><option value="telegram">Telegram</option><option value="discord">Discord</option>
      </select>
      <input aria-label="Human sender numeric ID" className={inputClass} placeholder="Human sender ID (digits)" value={sender} disabled={busy} onChange={e => setSender(e.currentTarget.value)} />
      <input aria-label="Granted session IDs" className={inputClass} placeholder="Session IDs, separated by commas" value={sessions} disabled={busy || allSessions} onChange={e => setSessions(e.currentTarget.value)} />
    </div>
    <label className="mt-2 flex items-center gap-2"><input type="checkbox" checked={allSessions} disabled={busy} onChange={e => setAllSessions(e.currentTarget.checked)} /> Access all sessions on this installation</label>
    <label className="mt-2 flex items-center gap-2"><input type="checkbox" checked={programs} disabled={busy} onChange={e => setPrograms(e.currentTarget.checked)} /> Allow installation-wide program approval and permanent program denial</label>
    <p className="text-meta">Use your own numeric user ID, not a bot name. WhatsApp uses the sender's number including country code, without +. Program approval changes the Approved Program List for the entire installation. Software installation and permission-mode changes remain desktop-only.</p>
    <button type="button" className={`${inputClass} mt-2`} disabled={busy || !/^\d+$/.test(sender)} onClick={() => void update({ bridge, senderId: sender, sessionIds: sessions.split(/[\s,]+/).filter(Boolean), allSessions, approvePrograms: programs }, true)}>Save operator grant</button>
    {error && <p role="alert" className="text-[var(--status-red)]">{error}</p>}
    <ul className="pl-4">{operators.map(grant => <li key={`${grant.bridge}:${grant.senderId}`} className="mt-2">
      {grant.bridge}: {grant.senderId} · {grant.allSessions ? "all sessions" : `${grant.sessionIds.length} selected sessions`} · {grant.approvePrograms ? "program approval enabled" : "no program approval"}
      <button type="button" className={`${inputClass} ml-2`} disabled={busy} onClick={() => void update(grant, false)}>Revoke</button>
    </li>)}</ul>
  </section>;
}
