import * as React from "react";
import {
  collectBrowserSetupFacts,
  formatBrowserSetupFacts,
  formatStorageBytes,
  type BrowserEngine,
  type BrowserSetupAction,
  type BrowserSetupFacts,
  type StorageGrouping,
} from "../../../../../web-libs/kandelo-session/src/browser-setup-diagnosis";
import {
  deleteStorageItem,
  readStorageInventory,
  storageItemLoss,
  type StorageInventory,
  type StorageItem,
} from "../../../../../web-libs/kandelo-session/src/browser-storage-inventory";

/** What the screen says; a setup diagnosis or a preflight warning. */
export interface StorageProblem {
  title: string;
  explanation: string;
  evidence: string[];
  certainty: "confirmed" | "likely" | "unknown";
  grouping: StorageGrouping;
  actions: BrowserSetupAction[];
}

function siteSettingsSteps(engine: BrowserEngine, host: string): React.ReactNode {
  switch (engine) {
    case "firefox":
      return <>Paste <code>about:preferences#privacy</code> into the address bar, choose <strong>Manage Data…</strong> under Cookies and Site Data, search for <code>{host}</code>, and remove the entries you no longer need.</>;
    case "chromium":
      return <>Paste <code>chrome://settings/content/all</code> into the address bar (in Edge, <code>edge://settings/content/all</code>), search for <code>{host}</code>, and delete the data you no longer need.</>;
    case "webkit":
      return <>In Safari, open <strong>Settings → Privacy → Manage Website Data…</strong>, search for <code>{host}</code>, and remove the entries you no longer need.</>;
    default:
      return <>Open your browser’s site data settings, find <code>{host}</code>, and remove the data you no longer need.</>;
  }
}

function itemLabel(item: StorageItem): { name: string; note: string } {
  switch (item.kind) {
    case "computer":
      return { name: item.title, note: `${item.retention === "saved" ? "Kept" : "Temporary"} computer · last opened ${new Date(item.lastOpenedAt).toLocaleDateString()}` };
    case "unreadable-computer":
      return { name: "Unreadable computer", note: item.problem };
    case "cached-downloads":
      return { name: "Cached downloads", note: `${item.entries} file${item.entries === 1 ? "" : "s"} Kandelo can download again` };
    case "image-exports":
      return { name: "Unfinished image exports", note: "Disk images staged for export and never saved" };
    case "experimental-persistence":
      return { name: "Experimental persistent computers", note: "Manage these through their ?experimentalPersistence= links or the browser’s site data settings" };
  }
}

function ConfirmDeletion({ item, onCancel, onConfirm }: { item: StorageItem; onCancel: () => void; onConfirm: () => void }) {
  const dialog = React.useRef<HTMLDialogElement>(null);
  React.useEffect(() => {
    const element = dialog.current;
    element?.showModal();
    return () => element?.close();
  }, []);
  const { name } = itemLabel(item);
  const verb = item.kind === "cached-downloads" ? "Clear" : "Delete";
  return <dialog ref={dialog} className="kstorage-confirm" aria-labelledby="kstorage-confirm-title"
    onCancel={event => { event.preventDefault(); onCancel(); }}>
    <h2 id="kstorage-confirm-title">{verb} {name}?</h2>
    <p>{storageItemLoss(item)}</p>
    <p>This frees about {formatStorageBytes(item.bytes)}.</p>
    <div className="kstorage-actions">
      <button type="button" autoFocus onClick={onCancel}>Cancel</button>
      <button type="button" className="kstorage-danger" onClick={onConfirm}>{verb} {name}</button>
    </div>
  </dialog>;
}

function StorageManager({ onChanged }: { onChanged: () => void }) {
  const [inventory, setInventory] = React.useState<StorageInventory | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [confirming, setConfirming] = React.useState<StorageItem | null>(null);
  const [busy, setBusy] = React.useState(false);
  const [freed, setFreed] = React.useState(0);
  const load = React.useCallback(() => {
    readStorageInventory().then(setInventory, cause => setError(`Kandelo could not list its storage: ${String(cause)}`));
  }, []);
  React.useEffect(load, [load]);
  const remove = async (item: StorageItem) => {
    setConfirming(null);
    setBusy(true);
    setError(null);
    try {
      await deleteStorageItem(item);
      setFreed(total => total + item.bytes);
      onChanged();
    } catch (cause) {
      setError(`${itemLabel(item).name} was not deleted: ${cause instanceof Error ? cause.message : String(cause)}`);
    } finally {
      setBusy(false);
      load();
    }
  };
  if (inventory === null) return error ? <p role="alert">{error}</p> : <p>Measuring Kandelo’s storage at this address…</p>;
  const items = [...inventory.items].sort((left, right) => right.bytes - left.bytes);
  return <div className="kstorage-manager">
    {items.length === 0
      ? <p>{inventory.problems.length === 0
        ? "Kandelo has no computers or cached downloads stored at this address."
        : "Kandelo could not read all of its storage at this address, so it cannot list what is there."}</p>
      : <ul className="kstorage-items" aria-label="Kandelo storage at this address">
        {items.map(item => {
          const { name, note } = itemLabel(item);
          return <li key={item.key}>
            <div className="kstorage-item-text"><strong>{name}</strong><span>{note}</span></div>
            <span className="kstorage-size">{formatStorageBytes(item.bytes)}</span>
            {item.kind !== "experimental-persistence" &&
              <button type="button" disabled={busy} onClick={() => setConfirming(item)}
                aria-label={`${item.kind === "cached-downloads" ? "Clear" : "Delete"} ${name}`}>
                {item.kind === "cached-downloads" ? "Clear" : "Delete"}
              </button>}
          </li>;
        })}
      </ul>}
    {inventory.problems.length > 0 && <ul className="kstorage-evidence kstorage-note" aria-label="Storage Kandelo could not read">
      {inventory.problems.map(problem => <li key={problem}>{problem}</li>)}
    </ul>}
    {freed > 0 && <p role="status">Freed about {formatStorageBytes(freed)}. Choose <strong>Try again</strong> when you are done.</p>}
    {error && <p role="alert">{error}</p>}
    {confirming && <ConfirmDeletion item={confirming} onCancel={() => setConfirming(null)} onConfirm={() => void remove(confirming)} />}
  </div>;
}

function UsageMeter({ facts }: { facts: BrowserSetupFacts }) {
  const estimate = facts.estimate;
  if (estimate === null || estimate.quota <= 0) return null;
  const percent = Math.min(100, Math.round(estimate.usage / estimate.quota * 100));
  return <div className="kstorage-meter">
    <div className="kstorage-meter-values">
      <span>This address uses <strong>{formatStorageBytes(estimate.usage)}</strong></span>
      <span>Limit {formatStorageBytes(estimate.quota)}</span>
    </div>
    <progress value={Math.min(estimate.usage, estimate.quota)} max={estimate.quota} aria-label={`Storage used at this address: ${percent}% of the reported limit`} />
  </div>;
}

function RemoveStaleRegistration({ facts }: { facts: BrowserSetupFacts }) {
  const [state, setState] = React.useState<"idle" | "confirm" | "done" | string>("idle");
  const stale = facts.registrations?.find(registration => registration.scope === facts.expectedScopeUrl
    && registration.activeScript !== facts.expectedScriptUrl);
  if (!stale) return null;
  const remove = async () => {
    try {
      const registration = await navigator.serviceWorker.getRegistration(stale.scope);
      if (!registration || registration.scope !== stale.scope) throw new Error("the registration is gone");
      await registration.unregister();
      setState("done");
    } catch (cause) { setState(`The registration was not removed: ${String(cause)}`); }
  };
  if (state === "done") return <p role="status">The older service worker was removed. Choose <strong>Try again</strong>.</p>;
  if (state === "confirm") {
    return <p>Remove the service worker registered to <code>{stale.activeScript}</code>? Pages that rely on it at this address stop working offline until they register it again. No computers are deleted.{" "}
      <button type="button" onClick={() => void remove()}>Remove it</button>{" "}
      <button type="button" onClick={() => setState("idle")}>Cancel</button></p>;
  }
  return <>
    <p><button type="button" onClick={() => setState("confirm")}>Remove the older service worker…</button></p>
    {state !== "idle" && <p role="alert">{state}</p>}
  </>;
}

export function StorageTroubleshooter({ problem, facts, rawError, onContinue, onFactsChanged }: {
  problem: StorageProblem;
  facts: BrowserSetupFacts;
  /** The browser's original error, kept for bug reports. */
  rawError?: string;
  /** Preflight only: start Kandelo despite the warning. */
  onContinue?: () => void;
  onFactsChanged?: (facts: BrowserSetupFacts) => void;
}) {
  const { grouping } = problem;
  const refreshFacts = () => {
    void collectBrowserSetupFacts({
      serviceWorkerUrl: facts.expectedScriptUrl ?? undefined,
      serviceWorkerScopeUrl: facts.expectedScopeUrl ?? undefined,
      probeWrite: false,
    }).then(next => onFactsChanged?.({ ...next, writeProbe: facts.writeProbe, script: facts.script }));
  };
  const storageCause = problem.actions.includes("free-space");
  return <section className="kstorage" aria-labelledby="kstorage-title">
    <p className="kstorage-eyebrow">{onContinue ? "Before Kandelo starts" : "Kandelo could not start"}</p>
    <h1 id="kstorage-title">{problem.title}</h1>
    {problem.certainty !== "confirmed" &&
      <p className="kstorage-certainty">{problem.certainty === "likely" ? "Likely cause, based on the checks below." : "Cause not found."}</p>}
    <p>{problem.explanation}</p>
    {problem.certainty === "unknown" && rawError && <pre role="alert" className="kstorage-raw">{rawError}</pre>}
    {problem.evidence.length > 0 && <>
      <h2>What Kandelo checked</h2>
      <ul className="kstorage-evidence">{problem.evidence.map(line => <li key={line}>{line}</li>)}</ul>
    </>}
    {storageCause && <UsageMeter facts={facts} />}

    {storageCause && <>
      <h2>Storage is shared by address</h2>
      <p>{grouping.explanation}</p>
      {grouping.alternateUrl && problem.actions.includes("alternate-address") && <p>
        For local development you can open <a href={grouping.alternateUrl}>{grouping.alternateUrl}</a>, which this browser stores separately.
        It starts empty: computers saved at this address do not appear there.
      </p>}
    </>}

    {storageCause && <>
      <h2>Free space at this address</h2>
      <p>Only data stored at {new URL(facts.pageUrl).origin} is listed here.
        {grouping.sharedAcrossPorts ? " Data from other addresses in the same group can be removed from those addresses, or through the browser’s site data settings." : ""}</p>
      <StorageManager onChanged={refreshFacts} />
    </>}

    {problem.actions.includes("site-settings") && <>
      <h2>Browser site data settings</h2>
      <p>{siteSettingsSteps(grouping.engine, grouping.host)} Removing a site’s data there deletes every computer saved at that address.</p>
    </>}

    {problem.actions.includes("remove-stale-registration") && <RemoveStaleRegistration facts={facts} />}

    {!storageCause && grouping.alternateUrl && problem.actions.includes("alternate-address") &&
      <p>For local development, open <a href={grouping.alternateUrl}>{grouping.alternateUrl}</a> instead.</p>}

    <div className="kstorage-actions">
      {onContinue && <button type="button" onClick={onContinue}>Start Kandelo anyway</button>}
      <button type="button" className={onContinue ? undefined : "kstorage-primary"} onClick={() => location.reload()}>Try again</button>
    </div>

    <details className="kstorage-details">
      <summary>Technical details</summary>
      {rawError && <><p>Browser error:</p><pre>{rawError}</pre></>}
      <p>Checks:</p>
      <pre>{formatBrowserSetupFacts(facts)}</pre>
    </details>
  </section>;
}
