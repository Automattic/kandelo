// Mounts the boot screen over a real ActiveComputer so a test can drive the
// VFS image progress channel directly. Nothing here stubs the UI: the bar
// under test is the one the Kandelo page renders while a computer boots.

import * as React from "react";
import * as ReactDOM from "react-dom/client";

// Load the page's real stylesheets so the bar under test has the dimensions
// a user actually sees; an unstyled bar is a zero-height div.
import "../../pages/kandelo/tokens.css";
import "../../pages/kandelo/styles.css";

import { ActiveComputerProvider } from "../../pages/kandelo/kernel-host/react";
import { Shell } from "../../pages/kandelo/panes/Shell";
import { ComputerProgressOverlay } from "../../pages/kandelo/panes/ComputerProgressOverlay";
import {
  ActiveComputer,
  type ComputerProgress,
} from "../../../../web-libs/kandelo-session/src/kernel-host";

export interface BootProgressFixture {
  setProgress(progress: ComputerProgress | null): void;
  finishBoot(): void;
  unmount(): void;
}

export function mountBootScreen(container: HTMLElement): BootProgressFixture {
  const host = new ActiveComputer({ status: "booting" });
  const root = ReactDOM.createRoot(container);
  root.render(
    React.createElement(
      ActiveComputerProvider,
      { host },
      React.createElement(ComputerProgressOverlay, {}),
      React.createElement(Shell, {}),
    ),
  );
  return {
    setProgress(progress) {
      host.setComputerProgress(progress);
    },
    finishBoot() {
      host.setStatus("running");
    },
    unmount() {
      root.unmount();
    },
  };
}
