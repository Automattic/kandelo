import * as React from "react";
import { readPrivateNetwork, savePrivateNetwork } from "../private-network-settings";

export function PrivateNetworkSettings({ computerId, busy, reboot }: {
  computerId: string;
  busy: boolean;
  reboot: () => Promise<void>;
}) {
  const [saved, setSaved] = React.useState(() => readPrivateNetwork(computerId));
  const [url, setUrl] = React.useState(saved?.url ?? "");
  const [token, setToken] = React.useState("");
  const [applying, setApplying] = React.useState(false);
  const [error, setError] = React.useState<string>();
  const apply = async (enabled: boolean) => {
    setError(undefined);
    try {
      const next = enabled ? { url: url.trim(), token: token.trim() || saved?.token || "" } : undefined;
      savePrivateNetwork(computerId, next);
      setSaved(next);
      setToken("");
      setApplying(true);
      await reboot();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setApplying(false);
    }
  };

  return <details open={saved ? true : undefined}>
    <summary>Private network</summary>
    <form onSubmit={event => { event.preventDefault(); void apply(true); }}>
      <p className="knetwork-note">Use a private TCP and UDP gateway for this computer. Applying the setting restarts the computer.</p>
      <label className="knetwork-field">
        Gateway URL
        <input type="url" required value={url} placeholder="wss://gateway.example/network" onChange={event => setUrl(event.target.value)} />
      </label>
      <label className="knetwork-field">
        Gateway token
        <input type="password" autoComplete="off" required={!saved} value={token}
          placeholder={saved ? "Saved token" : undefined} onChange={event => setToken(event.target.value)} />
      </label>
      <div className="knetwork-actions">
        <button className="kshare-btn" disabled={busy || applying}>Apply and restart</button>
        {saved && <button className="kshare-btn" type="button" disabled={busy || applying}
          onClick={() => void apply(false)}>Turn off and restart</button>}
      </div>
      {error && <p className="knetwork-error" role="alert">{error}</p>}
    </form>
  </details>;
}
