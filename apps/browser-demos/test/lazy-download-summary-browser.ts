import "../pages/kandelo/tokens.css";
import "../pages/kandelo/styles.css";
import * as React from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { ActiveComputerProvider } from "../pages/kandelo/kernel-host/react";
import { LazyDownloadToasts } from "../pages/kandelo/app/LazyDownloadToasts";
import type { ActiveComputer } from "../../../web-libs/kandelo-session/src/kernel-host";
export { ActiveComputer } from "../../../web-libs/kandelo-session/src/kernel-host";

export function mountLazyDownloadToasts(host: ActiveComputer): () => void {
  const element = document.createElement("div");
  document.body.append(element);
  const root = createRoot(element);
  flushSync(() => root.render(React.createElement(ActiveComputerProvider, { host, children: React.createElement(LazyDownloadToasts) })));
  return () => { root.unmount(); element.remove(); };
}
