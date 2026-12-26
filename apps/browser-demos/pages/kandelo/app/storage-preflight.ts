import {
  collectBrowserSetupFacts,
  storagePreflightWarning,
  type BrowserSetupFacts,
  type StoragePreflightWarning,
} from "../../../../../web-libs/kandelo-session/src/browser-setup-diagnosis";
import { deploymentScopeFromServiceWorkerUrl } from "../../../../../web-libs/kandelo-session/src/deployment-scope";

/** The service worker this deployment registers, as absolute URLs. */
export function serviceWorkerLocation(): { scriptUrl: string; scopeUrl: string } {
  const scriptUrl = new URL(import.meta.env.BASE_URL + "service-worker.js", location.href).href;
  const scopePath = deploymentScopeFromServiceWorkerUrl(scriptUrl, location.href);
  return { scriptUrl, scopeUrl: new URL(scopePath, location.href).href };
}

/**
 * Check storage before boot. The write probe runs only while no Kandelo
 * service worker controls the page, which is when the browser must store the
 * worker's script; a controlled page only reads the estimate, so ordinary
 * loads do not write a probe each time.
 */
export async function runStoragePreflight(): Promise<{ facts: BrowserSetupFacts; warning: StoragePreflightWarning } | null> {
  // Pages that cannot register at all fail at once with their own diagnosis.
  if (!window.isSecureContext || !("serviceWorker" in navigator)) return null;
  const { scriptUrl, scopeUrl } = serviceWorkerLocation();
  const controlled = navigator.serviceWorker.controller?.scriptURL === scriptUrl;
  const facts = await collectBrowserSetupFacts({ serviceWorkerScopeUrl: scopeUrl, probeWrite: !controlled });
  const warning = storagePreflightWarning({ ...facts, expectedScriptUrl: scriptUrl });
  return warning === null ? null : { facts: { ...facts, expectedScriptUrl: scriptUrl }, warning };
}
