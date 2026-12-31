// Runs in a Node process of its own, see ../ends-at-each-step.test.ts. Its
// arguments are the program and what to try, `step:how`. Prints what came of each.
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { BroadcastChannel } from "node:worker_threads";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { NodeComputer } from "../../src/owner/node/computer";

const [program, ...cases] = process.argv.slice(2);
const steps = process.env.KANDELO_TEST_STEPS!;
const fs = KandeloImageFs.create();
for (const directory of ["/bin", "/tmp"]) fs.mkdir(directory, 0o755);
fs.writeFile("/bin/probe", readFileSync(program!), 0o755);

let output = "", heard = (): void => {};
const computer = new NodeComputer({
  onStdout: (_pid, bytes) => { output += new TextDecoder().decode(bytes); heard(); },
});
await computer.start({ from: fs.exportImage() });
// end-workers-at-steps.cjs says here that it took a Worker away.
const taken = new BroadcastChannel("kandelo-test-steps");
const results: Record<string, { said: string; status: number; milliseconds: number }> = {};
for (const name of cases) {
  const [step, how] = name.split(":") as [string, string];
  output = "";
  const ready = new Promise<void>((resolve) => { heard = () => { if (output.includes("ready\n")) resolve(); }; });
  const { pid, exit } = await computer.spawn("/bin/probe", ["/bin/probe", how], { stdin: "open" });
  await ready;
  const reached = step ? new Promise((resolve) => { taken.onmessage = resolve; }) : undefined;
  if (step) writeFileSync(join(steps, step), "");
  const begin = Date.now();
  computer.appendStdinData(pid, new TextEncoder().encode("\n"));
  const status = await exit;
  results[name] = { said: output.replace("ready\n", "").trim(), status, milliseconds: Date.now() - begin };
  // A program's end is known before its Worker sends its last message.
  await reached;
}
await computer.destroy();
taken.close();
console.log(`RESULTS ${JSON.stringify(results)}`);
