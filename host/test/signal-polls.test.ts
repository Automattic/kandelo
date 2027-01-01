// A program linked with `-fkandelo-signal-polls` gets signals while it
// computes. The browser runs the same cases in
// apps/browser-demos/test/signal-polls.spec.ts.
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { TEST_MEMORY_GROUPS } from "./support/memory-group";
import { CASES, Cases, LAYOUTS } from "./support/signal-polls";
import { signalPollsImage } from "./support/signal-polls-image";

const diagnostics: string[] = [], cases = new Cases();
const host = new NodeComputer({
  onStdout: cases.onOutput, onStderr: cases.onOutput,
  onHostDiagnostic: ({ message }) => { diagnostics.push(message); },
}, { memoryGroups: TEST_MEMORY_GROUPS, onPtyOutput: cases.onPtyOutput });

beforeAll(async () => { await host.start({ from: await signalPollsImage() }); }, 120_000);
afterAll(() => host.destroy());

describe.each(LAYOUTS)("signals while a program computes (%s)", (layout) => {
  it.each(CASES)("%s", async (name) => {
    const run = await cases.run(internals(host), layout, name);
    expect(run, JSON.stringify(diagnostics)).toMatchObject({ status: 0 });
    expect(run.output).toContain(`PASS ${name}`);
    expect(diagnostics).toEqual([]);
  }, 20_000);
});
