// Kandelo entry point. Builds a LiveKernelHost over a real BrowserKernel
// (kernel.wasm + rootfs.vfs + bash.wasm). Shell panes attach to real PTYs.

import * as React from "react";
import * as ReactDOM from "react-dom/client";
import { initializeTheme } from "./app/theme";
import { SessionInvitationPreview } from "./app/SessionInvitationPreview";
import { App } from "./app/App";
import { SetupStatus } from "./app/SetupStatus";
import { StorageTroubleshooter } from "./app/StorageTroubleshooter";
import { runStoragePreflight } from "./app/storage-preflight";
import { PERSISTENCE_RELEASE_WARNING } from "./app/PersistenceReleaseWarning";
import { KernelHostProvider } from "./kernel-host/react";
import type { KernelHost } from "./kernel-host";
import { COMPUTER_QUERY_PARAM, readKandeloBootQuery } from "./url-state";
import { sessionInvitation } from "../../lib/network-session";
import { recordPageLoad } from "./app/usage-events";
import {
  BootDescriptorError,
  decodeBootDescriptor,
} from "../../../../web-libs/kandelo-session/src/boot-descriptor";

const container = document.getElementById("kandelo-root");
if (!container) {
  throw new Error('No #kandelo-root element in the page.');
}

const qs = new URLSearchParams(location.search);
const bootQuery = readKandeloBootQuery(location.search);
// `?fb=test` is an app-level dev toggle for the framebuffer probe. It is
// deliberately NOT part of any image's demo.json: it belongs to whoever is
// debugging the host, not to the machine.
const fbDemo = qs.get("fb"); // "test" | null
const experimentalPersistenceName = qs.get("experimentalPersistence");
const requestedPersistenceMode = qs.get("experimentalPersistenceMode");
const requestedPersistenceIntegrity = qs.get("experimentalPersistenceIntegrity");

initializeTheme();
const root = ReactDOM.createRoot(container);
let invitationOpen = true;
let invitationDismissed = false;
const mount = (host: KernelHost, invitation: ReturnType<typeof sessionInvitation>) => {
  root.render(
    <React.StrictMode>
      <KernelHostProvider host={host}>
        <App invitationOpen={invitationOpen} invitationDismissed={invitationDismissed} initialInvitation={invitation} />
      </KernelHostProvider>
    </React.StrictMode>,
  );
};

void (async () => {
  let invitation: ReturnType<typeof sessionInvitation> = null;
  let setupError: string | undefined;
  let setupFailure: unknown;
  const renderStatus = () => root.render(<SetupStatus error={setupError} failure={setupFailure} />);
  renderStatus();
  const closePreview = () => { invitationOpen = false; renderStatus(); };
  const dismissPreview = () => { invitationDismissed = true; closePreview(); };
  try {
    if (experimentalPersistenceName?.startsWith("computer-")) {
      throw new Error("The computer- namespace is reserved for Library computers. Use a ?computer= URL to reopen one; existing experimental storage is not imported or reset.");
    }
    if (requestedPersistenceIntegrity === "sha256") {
      // The parameter chose SHA-256 page checks, an opt-in experiment that
      // is retired. Persistent images always use CRC32C now; refuse rather
      // than silently create a computer with different checking.
      throw new Error("experimentalPersistenceIntegrity=sha256 is no longer supported; persistent images always use CRC32C checks");
    }
    if (requestedPersistenceMode !== null &&
      requestedPersistenceMode !== "fixed" && requestedPersistenceMode !== "resizable") {
      throw new Error("experimental persistence mode must be fixed or resizable");
    }
    if (requestedPersistenceMode !== null && experimentalPersistenceName === null) {
      throw new Error("experimental persistence mode requires a computer name");
    }
    const experimentalPersistenceMode = requestedPersistenceMode === "resizable" ? "resizable" : "fixed";
    if (qs.has(COMPUTER_QUERY_PARAM) && (experimentalPersistenceName !== null || bootQuery.vfsImageUrl !== null || location.hash)) {
      throw new Error("A saved computer URL cannot also select another image, experimental computer, or boot link");
    }
    // Warn before boot when this site's storage refuses writes or is nearly
    // full: Firefox then cannot install the service worker, and no browser
    // can save computers. The visitor decides whether to start anyway.
    const storageWarning = await runStoragePreflight().catch(() => null);
    if (storageWarning !== null) {
      await new Promise<void>(resolve => {
        const render = (facts = storageWarning.facts) => root.render(<div className="kstorage-page">
          <StorageTroubleshooter problem={storageWarning.warning} facts={facts} onContinue={resolve}
            onFactsChanged={next => render(next)} />
        </div>);
        render();
      });
      renderStatus();
    }
    if (experimentalPersistenceName !== null && !window.confirm(
      `Experimental persistence for computer "${experimentalPersistenceName}"?\n\n` +
      (experimentalPersistenceMode === "resizable"
        ? "File creation, appends, and metadata changes use an experimental journal. "
        : "Only overwrites within existing files persist. Creating files, appending, truncating, and renaming will fail. ") +
      "Data stays in this browser profile " +
      "and can be lost if site storage is cleared. Do not use valuable data.\n\n" + PERSISTENCE_RELEASE_WARNING,
    )) {
      throw new Error("experimental persistent computer boot was not approved");
    }
    invitation = sessionInvitation(location.href);
    // Show the invitation before host imports, image activation, or boot can wait.
    if (invitation) root.render(<SessionInvitationPreview invitation={invitation} close={closePreview} dismiss={dismissPreview} />);
    const activityInvitation = invitation?.offer;
    // URL fragments are untrusted input. A malformed or oversized #k1= boot
    // link must fail loudly here, not silently boot as if it were absent.
    const linkDescriptor = await decodeBootDescriptor(location.hash).catch(
      (err) => {
        if (err instanceof BootDescriptorError) {
          throw new Error(
            `Rejected #k1= boot link fragment: [${err.code}] ${err.message}`,
          );
        }
        throw new Error(
          `Rejected #k1= boot link fragment: ${
            err instanceof Error ? err.message : String(err)
          }`,
        );
      },
    );
    // A pre-fold-in `#k1=` link could carry a top-level `script: { text }`
    // field (superseded by `boot.inputs` + `boot.parameters.runScript`).
    // decodeBootDescriptor tolerates unknown fields, so such a link still
    // decodes and boots, but that script is never materialized or run.
    // Detect it here so live-setup can surface a visible boot-log notice
    // instead of silently dropping it.
    const legacyScriptIgnored =
      linkDescriptor !== null &&
      typeof (linkDescriptor as { script?: unknown }).script !== "undefined";
    // Classify the address before the host rewrites it (a cold load becomes
    // `?computer=`, and an invitation's query is removed).
    recordPageLoad({
      computer: qs.has(COMPUTER_QUERY_PARAM),
      vfsImage: bootQuery.vfsImageUrl !== null,
      descriptorLink: linkDescriptor !== null,
      descriptorScript: !!linkDescriptor?.boot.inputs?.length || linkDescriptor?.boot.parameters?.runScript !== undefined,
      invitation: invitation === null ? "none" : invitation.offer === undefined ? "network" : "activity",
    });

    // WHY: the restored image owns its shell and optional runtime entries.
    // Keeping every demo on one assembler prevents a demo-specific overlay
    // from replacing immutable bottle-backed lazy files before serialization.
    const host = await import("./kernel-host/live-setup")
      .then(({ createLiveHost }) => createLiveHost({
        managedComputers: experimentalPersistenceName === null,
        computerId: qs.get(COMPUTER_QUERY_PARAM),
        profile: bootQuery.profileId,
        vfsUrl: bootQuery.vfsImageUrl,
        fb: fbDemo === "test" ? "test" : "none",
        inputs: linkDescriptor?.boot.inputs ?? null,
        parameters: linkDescriptor?.boot.parameters ?? null,
        legacyScriptIgnored,
        experimentalPersistenceName,
        experimentalPersistenceMode,
        deferActivityLaunch: activityInvitation !== undefined,
      }));
    mount(host, invitation);
  } catch (err) {
    // Surface fetch / instantiation failures in the page so the user
    // doesn't have to open devtools to find out why nothing rendered.
    const detail = err instanceof Error ? err.message : String(err);
    setupError = detail;
    setupFailure = err;
    if (invitation && invitationOpen) {
      root.render(<SessionInvitationPreview invitation={invitation} close={closePreview} dismiss={dismissPreview} error={detail} />);
    } else renderStatus();
    console.error(err);
  }
})();
