import * as React from "react";
import * as ReactDOM from "react-dom/client";

import { ActiveComputerProvider } from "../../pages/kandelo/kernel-host/react";
import { Shell } from "../../pages/kandelo/panes/Shell";
import type {
  ActiveComputer,
  PtyHandle,
} from "../../../../web-libs/kandelo-session/src/kernel-host";
import { ExchangeSession } from "../../../../web-libs/kandelo-session/src/exchange-session";

export interface DelayedPtyShellFixture {
  resolveAttach(): void;
  unmount(): void;
  waitForAttachRequest(): Promise<void>;
}

export function mountDelayedPtyShell(
  container: HTMLElement,
): DelayedPtyShellFixture {
  let resolveAttachRequest!: () => void;
  let resolvePty!: (pty: PtyHandle) => void;
  const attachRequest = new Promise<void>((resolve) => {
    resolveAttachRequest = resolve;
  });
  const attachedPty = new Promise<PtyHandle>((resolve) => {
    resolvePty = resolve;
  });
  const pty: PtyHandle = {
    close() {},
    onData: () => () => {},
    resize() {},
    write() {},
  };
  const exchange = new ExchangeSession();
  const host = {
    attachPty: () => {
      resolveAttachRequest();
      return attachedPty;
    },
    getStatus: () => "running",
    subscribeStatus: () => () => {},
    // Shell reads the web preview to decide whether a loopback URL printed in
    // the terminal is reachable. This fixture has no computer behind it, so
    // report no preview rather than omitting the methods — a partial double
    // makes the component throw instead of failing the assertion under test.
    getWebPreview: () => null,
    subscribeWebPreview: () => () => {},
    // Shell's drop target reads the computer's exchange while rendering. No
    // kernel backs this fixture, so give it an exchange attached to none (no
    // consumer) rather than omitting the method.
    getExchange: () => exchange,
    // Shell asks for this while rendering, too.
    subscribeProgramsOfOtherVersion: () => () => {},
    getProgramsOfOtherVersion: () => false,
  } as unknown as ActiveComputer;

  const root = ReactDOM.createRoot(container);
  root.render(
    React.createElement(
      ActiveComputerProvider,
      { host },
      React.createElement(Shell, { autoFocus: true }),
    ),
  );

  return {
    resolveAttach: () => resolvePty(pty),
    unmount: () => root.unmount(),
    waitForAttachRequest: () => attachRequest,
  };
}
