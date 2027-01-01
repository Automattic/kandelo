/**
 * Where a computer's input comes from. `BrowserInputSource` listens to a page.
 * Node has none.
 */
export interface InputSource {
  /** Begin capturing. `report` takes each event as `host-input.ts` encodes it. */
  start(report: (record: Uint8Array) => void): void;

  /** Stop capturing; remove DOM listeners or clear timers. */
  stop(): void;
}
