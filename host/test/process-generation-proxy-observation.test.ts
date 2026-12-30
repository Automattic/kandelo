import { readFileSync } from "node:fs";
import ts from "typescript";
import { expect, it } from "vitest";
import type { ProcessGenerationEvent } from "../src/shared/process-generation-observation";
import { internals } from "../src/owner/internals";

for (const peer of ["node", "browser"] as const) {
  it(`${peer} actual proxy listener separates rebooted image IDs and rejects stale worker events`, async () => {
    const received: ProcessGenerationEvent[] = [];
    const options = { onProcessGenerationEvent: (event: ProcessGenerationEvent) => received.push(event) };
    const host = internals(peer === "node"
      ? new (await import("../src/owner/node/computer")).NodeComputer({}, options)
      : new (await import("../src/owner/browser/computer")).BrowserComputer({}, options));
    const file = new URL(`../src/owner/${peer}/computer.ts`, import.meta.url);
    const ast = ts.createSourceFile(file.pathname, readFileSync(file, "utf8"), ts.ScriptTarget.Latest, true);
    // Node drops stale process-generation events by comparing against
    // `observationWorker`. The browser listener drops every message from a
    // stale or unstarted Worker by comparing against the captured `worker`.
    // Either guard must reject the stale events exercised below.
    const ownWorker = peer === "node" ? "observationWorker" : "worker";
    const currentWorker = peer === "node" ? "this.worker" : "this.kernelWorkerHandle";
    const callbacks: ts.Expression[] = [];
    const visit = (node: ts.Node) => {
      if ((ts.isArrowFunction(node) || ts.isFunctionExpression(node))
          && new RegExp(`${currentWorker.replace(".", "\\.")} !== ${ownWorker}\\b`).test(node.getText(ast))
          && /this\.handleWorkerMessage\([^;]*, observationRealm\)/.test(node.getText(ast))) callbacks.push(node);
      ts.forEachChild(node, visit);
    };
    visit(ast);
    expect(callbacks).toHaveLength(1);
    const code = ts.transpileModule(`const listener = (${callbacks[0].getText(ast)});`, {
      compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.None },
    }).outputText;
    const bind = new Function(ownWorker, "observationRealm", `${code}\nreturn listener;`);
    const first = {}, second = {};
    const setCurrent = (worker: object, started = true) => Object.assign(host, {
      [peer === "node" ? "worker" : "kernelWorkerHandle"]: worker, workerStarted: started,
    });
    const event = { type: "process_generation_event", event: { kind: "admitted", pid: 41, executionId: 1 } };
    const send = (listener: (message: unknown) => void) => listener(peer === "node" ? event : { data: event });
    const oldListener = bind.call(host, first, 1);
    setCurrent(first); send(oldListener);
    const newListener = bind.call(host, second, 2);
    setCurrent(second); send(oldListener); send(newListener);
    setCurrent(second, false); send(newListener);
    expect(received).toEqual([
      { ...event.event, realmId: 1 }, { ...event.event, realmId: 2 },
    ]);
    expect(received.every(Object.isFrozen)).toBe(true);
    const source = ast.text;
    expect(source.indexOf("this.processGenerationRealm === Number.MAX_SAFE_INTEGER"))
      .toBeLessThan(source.indexOf("const observationRealm = ++this.processGenerationRealm"));
  });
}
