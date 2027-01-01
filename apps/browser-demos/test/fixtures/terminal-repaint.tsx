import * as React from "react";
import { createRoot } from "react-dom/client";
import { ActiveComputerProvider } from "../../pages/kandelo/kernel-host/react";
import { Shell, createShellTerminal } from "../../pages/kandelo/panes/Shell";
import type { ActiveComputer } from "../../../../web-libs/kandelo-session/src/kernel-host";
import { ExchangeSession } from "../../../../web-libs/kandelo-session/src/exchange-session";

const encoder = new TextEncoder();
const sessions = new Map<string, {
  history: Uint8Array[];
  listeners: Set<(bytes: Uint8Array) => void>;
}>();
const attachments: string[] = [];
const inputs: string[] = [];
const resizes: { path: string; cols: number; rows: number }[] = [];
let outputOnResize = false;
const exchange = new ExchangeSession();
const host = {
  getStatus: () => "running",
  subscribeStatus: () => () => {},
  getWebPreview: () => null,
  // Shell's drop target reads the computer's exchange while rendering. No
  // kernel backs this fixture, so give it an exchange attached to none (no
  // consumer) rather than omitting the method.
  getExchange: () => exchange,
  // Shell asks for this while rendering, too.
  subscribeProgramsOfOtherVersion: () => () => {},
  getProgramsOfOtherVersion: () => false,
  attachPty: async (path: string) => {
    attachments.push(path);
    let session = sessions.get(path);
    if (!session) {
      session = { history: [], listeners: new Set() };
      sessions.set(path, session);
    }
    const state = session;
    return {
      onData(callback: (bytes: Uint8Array) => void) {
        state.listeners.add(callback);
        for (const chunk of state.history) callback(chunk);
        return () => { state.listeners.delete(callback); };
      },
      resize(cols: number, rows: number) {
        resizes.push({ path, cols, rows });
        // Why: real PTYs can produce output in response to a winsize change.
        // Exercise that race only in the resize regression.
        if (outputOnResize) {
          const bytes = encoder.encode(`RESIZE ${cols} ${rows}\r\n`);
          for (const listener of state.listeners) listener(bytes);
        }
      },
      write(data: string) { inputs.push(`${path}:${data}`); },
      close() {},
    };
  },
} as unknown as ActiveComputer;

function Fixture() {
  const [active, setActive] = React.useState("tty-1");
  const [visible, setVisible] = React.useState(true);
  const [terminals, setTerminals] = React.useState([
    createShellTerminal(1), createShellTerminal(2),
  ]);
  return <ActiveComputerProvider host={host}>
    <button onClick={() => setActive("tty-1")}>TTY1</button>
    <button onClick={() => setActive("tty-2")}>TTY2</button>
    <button onClick={() => setVisible((current) => !current)}>Toggle terminal view</button>
    <button onClick={() => setTerminals([createShellTerminal(2)])}>Remove TTY1</button>
    <Shell visible={visible} autoFocus terminals={terminals} activeTerminalId={active}
      onActiveTerminalId={setActive} />
  </ActiveComputerProvider>;
}

const root = createRoot(document.getElementById("root")!);
root.render(<Fixture />);
Object.assign(window, {
  __terminalRepaint: {
    attachments, inputs, resizes,
    setOutputOnResize(value: boolean) { outputOnResize = value; },
    emit(path: string, data: string) {
      const session = sessions.get(path)!;
      const bytes = encoder.encode(data);
      session.history.push(bytes);
      if (session.history.length > 2048) session.history.shift();
      for (const listener of session.listeners) listener(bytes);
    },
    listeners(path: string) { return sessions.get(path)?.listeners.size ?? 0; },
  },
});
