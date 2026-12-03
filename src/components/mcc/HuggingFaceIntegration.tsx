import { useEffect, useState } from "react";
import { Database, ExternalLink } from "lucide-react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { connectHuggingFace, disconnectHuggingFace, getHuggingFaceState, type HuggingFaceAccountState } from "../../ipc/huggingface";
import { useModelControlStore } from "../../stores/modelControlStore";
import { Badge, SmallButton } from "./primitives";

export function HuggingFaceIntegration() {
  const [account, setAccount] = useState<HuggingFaceAccountState | null>(null);
  const [editing, setEditing] = useState(false);
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const invalidate = useModelControlStore(s => s.invalidateExplorerAccess);

  useEffect(() => {
    let current = true;
    void getHuggingFaceState().then(value => { if (current) setAccount(value); })
      .catch(() => { if (current) setError("Could not read Hugging Face connection status."); })
      .finally(() => { if (current) setBusy(false); });
    return () => { current = false; };
  }, []);

  const update = async (action: "connect" | "disconnect" | "refresh") => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const result = action === "connect" ? await connectHuggingFace(token)
        : action === "disconnect" ? await disconnectHuggingFace() : await getHuggingFaceState();
      setAccount(result);
      if (action !== "refresh") {
        setEditing(false);
        invalidate();
      }
    } catch (e) {
      // Never show a token or echo an IPC request in error text.
      setError(action === "connect" ? "Connection failed. Check your token, permissions and network." : "Could not update Hugging Face connection.");
    } finally { setToken(""); setBusy(false); }
  };

  return <article className="max-w-[960px] px-1 py-4" data-huggingface-integration>
    <div className="flex items-start gap-3">
      <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-panel border border-[var(--border)] text-[var(--mode-accent)]"><Database size={19}/></div>
      <div className="min-w-0 flex-1">
        <h3 className="m-0 text-subhead font-semibold text-[var(--text-primary)]">Hugging Face</h3>
        <p className={`mono m-0 mt-1 text-meta ${account?.connected ? "text-[var(--status-green)]" : "text-[var(--status-amber)]"}`}>
          {account?.connected ? `Connected · @${account.username}` : account?.stored ? "Saved token needs attention" : busy ? "Checking connection…" : "Not connected"}
        </p>
        <p className="m-0 mt-2 text-body leading-5 text-[var(--text-secondary)]">Connect your account to download gated models in Explorer. Public downloads do not require an account. Your token is validated and kept in secure keyring storage.</p>
        <div className="mt-2 flex flex-wrap items-center gap-2">
          <Badge tone={account?.connected ? "green" : "muted"}>{account?.connected ? "Account connected" : "Optional account"}</Badge>
          <SmallButton tone="blue" disabled={busy} onClick={() => void update("refresh")}>Check connection</SmallButton>
        </div>
        {(error || account?.error) && <p role="alert" className="mt-2 text-ui text-[var(--status-amber)]">{error ?? account?.error}</p>}
        {editing && <form className="mt-4 flex max-w-[650px] flex-col gap-2 rounded-panel border border-[var(--border)] p-3" onSubmit={e => { e.preventDefault(); if (token.trim() && !busy) void update("connect"); }}>
          <p className="m-0 text-body text-[var(--text-secondary)]">Create a fine-grained access token with read access to public gated repositories you have been granted access to. You can accept repository terms separately in your browser.</p>
          <div><SmallButton tone="blue" onClick={() => void openUrl("https://huggingface.co/settings/tokens").catch(() => setError("Could not open Hugging Face token settings."))}><span className="inline-flex items-center gap-1"><ExternalLink size={12}/> Create access token</span></SmallButton></div>
          <label className="text-ui text-[var(--text-secondary)]" htmlFor="hf-access-token">Hugging Face access token</label>
          <input id="hf-access-token" type="password" autoComplete="off" spellCheck={false} value={token} disabled={busy} onChange={e => setToken(e.currentTarget.value)} placeholder="hf_…" className="h-9 rounded-control border border-[var(--border)] bg-[var(--bg-base)] px-3 text-body text-[var(--text-primary)]"/>
          <div className="flex gap-2"><button type="submit" disabled={busy || !token.trim()} className="rounded-panel border border-[var(--border)] px-3 py-1.5 text-ui font-semibold text-[var(--mode-accent)] disabled:opacity-50">{busy ? "Connecting…" : "Connect"}</button><SmallButton tone="muted" disabled={busy} onClick={() => { setToken(""); setEditing(false); }}>Cancel</SmallButton></div>
        </form>}
      </div>
      <div className="flex shrink-0 gap-2">
        {!editing && <SmallButton tone="amber" disabled={busy} onClick={() => { setEditing(true); setError(null); }}>{account?.stored ? "Replace token" : "Connect"}</SmallButton>}
        {account?.stored && <SmallButton tone="red" disabled={busy} onClick={() => void update("disconnect")}>Disconnect</SmallButton>}
      </div>
    </div>
  </article>;
}
