import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, test } from "vitest";
import { NodeComputer } from "../src/owner/node/computer";
import { httpRetirementImage } from "./fixtures/http-retirement-image";
import { exerciseHttpRetirement, HttpRetirementTranscript } from "./fixtures/http-retirement-workload";

test("persistent Node HTTP timeout waves retire only host and unaccepted owners", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-http-retirement-"));
  const transcript = new HttpRetirementTranscript();
  let host: NodeComputer | undefined;
  let closed = true;
  try {
    const image = httpRetirementImage(directory);
    host = new NodeComputer({
      maxWorkers: 1,
      maxProgramMemoryBytes: 64 * 1024 * 1024,
      onStdout: (_pid, bytes) => transcript.append(bytes),
      onStderr: (_pid, bytes) => transcript.append(bytes),
    }, {
      kernelMaxPages: 1024,
    });
    closed = false;
    await host.start({ from: { file: image }, savedComputer: { name: join(directory, "journal") } });
    const process = await host.spawn("/bin/http-retirement", ["http-retirement", "8097"], {
      stdin: "open",
    }).then(({ pid, exit }) => { return { pid, exit }; });
    await transcript.waitFor("RETIREMENT_READY");
    const observations = await exerciseHttpRetirement(host, process.pid, transcript, 8097);
    expect(await process.exit).toBe(0);
    expect(observations.waves).toBe(12);
    console.info(`http retirement ${JSON.stringify(observations)}`);
    await host.destroy();
    expect(host.getPersistenceShutdownFailure()).toBeNull();
    closed = true;
    host = undefined;
  } catch (error) {
    if (error !== null && typeof error === "object" && (error as { retainTarget?: boolean }).retainTarget) closed = false;
    throw error;
  } finally {
    if (host !== undefined) {
      await host.destroy();
      closed = host.getPersistenceShutdownFailure() === null;
    }
    if (closed) rmSync(directory, { recursive: true, force: true });
    else console.error(`Retained HTTP retirement storage after uncertain close: ${directory}`);
  }
}, 120000);
