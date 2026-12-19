import * as React from "react";
import { HelpDialog } from "./HelpDialog";
import { StorageTroubleshooter } from "./StorageTroubleshooter";
import {
  collectBrowserSetupFacts,
  diagnoseBrowserSetup,
  errorChain,
  setupFailureStage,
  type BrowserSetupDiagnosis,
  type BrowserSetupFacts,
} from "../../../../../web-libs/kandelo-session/src/browser-setup-diagnosis";
import { serviceWorkerLocation } from "./storage-preflight";

type Checked = { facts: BrowserSetupFacts; diagnosis: BrowserSetupDiagnosis | null };

/**
 * Setup progress, or why setup failed. A service-worker failure, or any
 * failure while this site's storage refuses writes, gets the storage
 * troubleshooter; other failures keep their own message.
 */
export function SetupStatus({ error, failure }: { error?: string; failure?: unknown }) {
  const [helpOpen, setHelpOpen] = React.useState(false);
  const [checked, setChecked] = React.useState<Checked | null>(null);
  const stage = failure === undefined ? null : setupFailureStage(failure);
  React.useEffect(() => {
    if (failure === undefined) return;
    let current = true;
    const location = serviceWorkerLocation();
    void collectBrowserSetupFacts({
      serviceWorkerUrl: setupFailureStage(failure) === "service-worker" ? location.scriptUrl : undefined,
      serviceWorkerScopeUrl: location.scopeUrl,
    }).then(facts => {
      if (!current) return;
      setChecked({ facts, diagnosis: diagnoseBrowserSetup(facts, { stage: setupFailureStage(failure), chain: errorChain(failure) }) });
    }, () => {});
    return () => { current = false; };
  }, [failure]);
  const help = <>
    <p><button type="button" onClick={() => setHelpOpen(true)}>Help</button></p>
    {helpOpen && <HelpDialog onClose={() => setHelpOpen(false)} />}
  </>;

  if (stage === "service-worker") {
    return <div className="kstorage-page">
      {checked === null
        ? <p role="status">Kandelo could not set up its service worker. Checking this browser’s storage…</p>
        : <StorageTroubleshooter problem={checked.diagnosis!} facts={checked.facts} rawError={error}
          onFactsChanged={facts => setChecked({ ...checked, facts })} />}
      {help}
    </div>;
  }
  return <div style={{ padding: 32, maxWidth: 780 }}>
    <strong>{error ? "LiveKernelHost setup failed" : "Preparing this computer…"}</strong>
    {error && <pre role="alert" style={{ whiteSpace: "pre-wrap" }}>{error}</pre>}
    {checked?.diagnosis && <div className="kstorage-related">
      <StorageTroubleshooter problem={checked.diagnosis} facts={checked.facts}
        onFactsChanged={facts => setChecked({ ...checked, facts })} />
    </div>}
    {help}
  </div>;
}
