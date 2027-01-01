import { describe, expect, it } from "vitest";
import type { InputSource } from "../src/input/input-source";
import { NodeComputer, internals } from "../src/owner/node/computer.js";
import { BrowserComputer } from "../src/owner/browser/computer.js";
import { COMPUTER_REQUEST } from "../src/shared/request-record";
import { readComputerRequest } from "./support/computer-requests";

describe.each(["Node", "browser"] as const)("attachInputSource on the %s host", (kind) => {
  it("passes a source's records on, and stops it when another takes its place", () => {
    const sent: unknown[] = [];
    const send = (message: unknown) => { sent.push(message); };
    const host = kind === "Node" ? new NodeComputer() : new BrowserComputer();
    Object.assign(internals(host), { sendToWorker: send, initialized: true, workerStarted: true });
    let stopped = 0;
    let report!: (records: Uint8Array) => void;
    const source: InputSource = {
      start(to) { report = to; },
      stop() { stopped++; },
    };
    internals(host).attachInputSource(source);
    const records = new Uint8Array([1, 2, 3]);
    report(records);
    expect(sent).toHaveLength(1);
    const { kind: asked, values, body } = readComputerRequest(sent[0] as { record: Uint8Array });
    expect([asked, values[0], [...body]]).toEqual([COMPUTER_REQUEST.reportInput, 3, [1, 2, 3]]);
    internals(host).attachInputSource({ start() {}, stop() {} });
    expect(stopped).toBe(1);
  });
});
