import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect } from "../playwright-test";
import { opfsTest as test } from "./support/opfs-page";
import { httpRetirementImage } from "../../../host/test/fixtures/http-retirement-image";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";

test("persistent OPFS HTTP timeout waves release unaccepted ownership and preserve accepted peers", async ({ page, baseURL }, testInfo) => {
  test.setTimeout(120000);
  const directory = mkdtempSync(join(tmpdir(), "kandelo-opfs-http-retirement-"));
  let retainFixture = false;
  try {
    const image = httpRetirementImage(directory);
    const kernelUrl = new URL("/http-retirement-kernel.wasm", baseURL).href;
    const imageUrl = new URL("/http-retirement-base.img", baseURL).href;
    await page.route(kernelUrl, route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
    await page.route(imageUrl, route => route.fulfill({ body: readFileSync(image) }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const result = await page.evaluate(async parameters => {
      const { BrowserComputer, internals } = await import(parameters.kernelModule) as typeof import("../../../host/src/owner/browser/computer");
      const { exerciseHttpRetirement, HttpRetirementTranscript } = await import(parameters.workloadModule) as typeof import("../../../host/test/fixtures/http-retirement-workload");
      const transcript = new HttpRetirementTranscript();
      const root = await navigator.storage.getDirectory();
      const name = `http-retirement-${crypto.randomUUID()}`;
      const storage = await root.getDirectoryHandle(name, { create: true });
      const base = await storage.getFileHandle("base.img", { create: true });
      const response = await fetch(parameters.imageUrl);
      if (!response.ok || response.body === null) throw new Error("HTTP retirement base download failed");
      await response.body.pipeTo(await base.createWritable());
      const kernel = new BrowserComputer({
        maxProgramMemoryBytes: 64 * 1024 * 1024,
        maxWorkers: 1,
        onStdout: (_pid, bytes) => transcript.append(bytes),
        onStderr: (_pid, bytes) => transcript.append(bytes),
      }, {
        kernelMaxPages: 1024,
        memoryProfile: "constrained",
      });
      let clean = false;
      try {
        const kernelWasm = await (await fetch(parameters.kernelUrl)).arrayBuffer();
        await kernel.start({ from: { file: base }, kernel: kernelWasm, savedComputer: { name } });
        const bytes = await kernel.readFileFromVfs("/bin/http-retirement");
        if (bytes === null) throw new Error("HTTP retirement guest missing from mounted image");
        let started!: (pid: number) => void;
        const ready = new Promise<number>(resolve => { started = resolve; });
        const exited = kernel.spawn(bytes.buffer as ArrayBuffer, ["http-retirement", "8097"], { stdin: "open" }).then(({ pid, exit }) => { started(pid); return exit; });
        const pid = await Promise.race([ready, exited.then(code => { throw new Error(`HTTP retirement guest exited before admission (${code})`); })]);
        const result = await exerciseHttpRetirement(kernel, pid, transcript, 8097);
        const code = await exited;
        if (code !== 0) throw new Error(`HTTP retirement guest failed (${code}): ${transcript.text}`);
        return { ...result, pages: await internals(kernel).getKernelMemoryPages(), transcript: transcript.text };
      } finally {
        await kernel.destroy();
        clean = !internals(kernel).hasUnconfirmedKernelQuiescence() && kernel.getPersistenceShutdownFailure() === null;
        if (clean) await root.removeEntry(name, { recursive: true });
        else throw new Error(`Retained HTTP retirement storage after uncertain close: ${name}`);
      }
    }, { kernelUrl, imageUrl,
      kernelModule: `/@fs/${resolve(import.meta.dirname, "../../../host/src/owner/browser/computer.ts")}`,
      workloadModule: `/@fs/${resolve(import.meta.dirname, "../../../host/test/fixtures/http-retirement-workload.ts")}` });
    expect(result.waves).toBe(12);
    expect(result.pages).toBeLessThanOrEqual(1024);
    await testInfo.attach("http-retirement-memory", { contentType: "application/json", body: JSON.stringify(result) });
  } catch (error) {
    retainFixture = error !== null && typeof error === "object" && (error as { retainTarget?: boolean }).retainTarget === true;
    throw error;
  } finally {
    if (!retainFixture) rmSync(directory, { recursive: true, force: true });
    else console.error(`Retained HTTP retirement fixture after uncertain close: ${directory}`);
  }
});
