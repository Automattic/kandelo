import * as React from "react";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { ActiveComputerProvider } from "../pages/kandelo/kernel-host/react";
import { ComputerLibraryView } from "../pages/kandelo/views/ComputerLibrary";
import { JOURNALED_OPFS_IMAGE_STORAGE_FORMAT, type ComputerLibrary, type StoredComputer } from "../../../web-libs/kandelo-session/src/computer-library";
import { ActiveComputer } from "../../../web-libs/kandelo-session/src/kernel-host";

/** A library with one computer, whose start ends when `endStart` is called. */
export function mountLibrary() {
  const host = new ActiveComputer();
  const computer = { id: "one", title: "One", descriptor: host.getBootDescriptor(), retention: "saved", profileId: null,
    storageFormat: JOURNALED_OPFS_IMAGE_STORAGE_FORMAT, createdAt: 0, lastOpenedAt: 0, expiresAt: null } as unknown as StoredComputer;
  const snapshot = { current: null, computers: [computer], issues: [], storageProtected: false };
  const start = Promise.withResolvers<void>();
  const library = { getSnapshot: () => snapshot, subscribe: () => () => {}, refresh: async () => {}, open: () => start.promise } as unknown as ComputerLibrary;
  let closes = 0;
  const show = () => {
    const element = document.body.appendChild(document.createElement("div"));
    const root = createRoot(element);
    flushSync(() => root.render(React.createElement(ActiveComputerProvider, { host, children: React.createElement(ComputerLibraryView,
      { library, running: true, onOpened: () => { closes += 1; }, onCreate: async () => {} }) })));
    return () => { root.unmount(); element.remove(); };
  };
  return { show, endStart: async () => { start.resolve(); await start.promise; await new Promise((done) => setTimeout(done)); return closes; } };
}
