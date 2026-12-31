import { execFile } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { promisify } from "node:util";
import { afterAll, beforeAll, expect, it } from "vitest";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

// The kernel waits for a host's word about each Worker without a time limit.
// So the host has to notice every end, at each step of a Worker's life; #2910
// was one that it missed. Here a real computer loses its Workers.
let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  program = compileSdkFixture(
    new URL("./fixtures/ends-at-each-step.c", import.meta.url), ["-pthread"], { forkInstrument: true });
}, 600_000);
afterAll(() => program?.cleanup());

const REFUSED = "Resource temporarily unavailable";
/** What the program says if its new Worker ends at a step. A number is the status of a program that `exec` replaced. */
const EXPECTED: Record<string, Record<string, string | number>> = {
  // It ran nothing yet, so the call can still fail. A spawned program ends as one that the system killed.
  begins: { fork: REFUSED, vfork: REFUSED, spawn: "signal 9", exec: 128 + 9, thread: REFUSED },
  kandelo_life_lock_held: { fork: "signal 11", vfork: "signal 11", spawn: "signal 11", exec: 128 + 11, thread: REFUSED },
  "before-instance": { fork: "signal 11", vfork: "signal 11", spawn: "signal 11", exec: 128 + 11, thread: REFUSED },
  "after-instance": { fork: "signal 11", vfork: "signal 11", spawn: "signal 11", exec: 128 + 11, thread: REFUSED },
  fork_replay_ready: { fork: "signal 11", vfork: "signal 11" },
  thread_ready: { thread: REFUSED },
  // The end was known already. For exec this is the Worker of the old program.
  memory_quiescent: { fork: "exit 7", vfork: "exit 7", spawn: "exit 7", exec: 7 },
  // Nothing ends early, and the computer still works.
  "": { fork: "exit 7", vfork: "exit 7", spawn: "exit 7", exec: 7, thread: "joined" },
};

it("a parent hears of its child's or thread's Worker at whatever step it ends", async () => {
  const cases = Object.entries(EXPECTED).flatMap(([step, ways]) => Object.keys(ways).map((how) => `${step}:${how}`));
  // A refusal keeps nothing that the kernel or the host has only so many of.
  cases.unshift(...Array<string>(40).fill("begins:fork"), ...Array<string>(40).fill("begins:thread"));
  const steps = mkdtempSync(join(tmpdir(), "worker-steps-"));
  const support = (name: string) => fileURLToPath(new URL(`./support/${name}`, import.meta.url));
  const tsx = pathToFileURL(createRequire(import.meta.url).resolve("tsx")).href;
  try {
    const { stdout, stderr } = await promisify(execFile)(
      process.execPath, ["--import", tsx, support("ends-at-each-step.ts"), program.programPath, ...cases], {
        env: { ...process.env, KANDELO_TEST_STEPS: steps, NODE_OPTIONS: `--require=${support("end-workers-at-steps.cjs")}` },
        timeout: 100_000, killSignal: "SIGKILL", maxBuffer: 1 << 24,
      });
    const line = stdout.split("\n").find((text) => text.startsWith("RESULTS "));
    expect(line, stderr).toBeDefined();
    const results = JSON.parse(line!.slice("RESULTS ".length)) as
      Record<string, { said: string; status: number; milliseconds: number }>;
    for (const [step, ways] of Object.entries(EXPECTED)) {
      for (const [how, said] of Object.entries(ways)) {
        const name = `${step}:${how}`;
        expect({ name, ...results[name], milliseconds: 0 }).toEqual({
          name, milliseconds: 0, ...(typeof said === "number" ? { said: "", status: said } : { said, status: 0 }),
        });
        // The kernel gives a Worker that sends no last message up to 5 s. One that is gone sends none.
        expect(results[name]!.milliseconds, name).toBeLessThan(4_000);
      }
    }
  } finally {
    rmSync(steps, { recursive: true, force: true });
  }
}, 120_000);
