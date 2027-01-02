import { readFileSync } from "node:fs";
import { afterAll, beforeAll, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeComputerInternals } from "../src/owner/node/computer";
import { mostTasksOf } from "../src/shared/browser/most-tasks";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

let program: ReturnType<typeof compileSdkFixture>;
beforeAll(() => {
  program = compileSdkFixture(
    new URL("./fixtures/ends-at-each-step.c", import.meta.url), ["-pthread"], { forkInstrument: true });
}, 600_000);
afterAll(() => program?.cleanup());

it("a program hears that the host can run no more processes and threads", async () => {
  const fs = KandeloImageFs.create();
  for (const directory of ["/bin", "/tmp"]) fs.mkdir(directory, 0o755);
  fs.writeFile("/bin/probe", readFileSync(program.programPath), 0o755);
  let output = "";
  const computer = new NodeComputerInternals({ mostTasks: 1, onStdout: (_pid, bytes) => { output += new TextDecoder().decode(bytes); } });
  await computer.start({ from: fs.exportImage() });
  try {
    const run = async (how: string) => {
      output = "";
      const { exit } = await computer.spawn("/bin/probe", ["/bin/probe", how], { stdin: new Uint8Array([10]) });
      return `${await exit} ${output.replace("ready\n", "").trim()}`.trim();
    };
    for (const how of ["fork", "vfork", "spawn", "thread"]) expect(await run(how), how).toBe("0 Resource temporarily unavailable");
    // It replaces the program, which is no second one.
    expect(await run("exec")).toBe("7");
  } finally {
    await computer.destroy();
  }
}, 60_000);

it("only Firefox has a limit that it does not tell", () => {
  expect(mostTasksOf("Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:162.0) Gecko/20100101 Firefox/162.0")).toBe(448);
  expect(mostTasksOf("Mozilla/5.0 (Macintosh) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/160.0.0.0 Safari/537.36")).toBeUndefined();
  expect(mostTasksOf("Mozilla/5.0 (Macintosh) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.2 Safari/605.1.15")).toBeUndefined();
});
