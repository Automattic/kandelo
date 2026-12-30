import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from "./support/browser-memory-boundary";

// The browser half of host/test/machine-replication.test.ts: a BrowserKernel
// records its replication log, and the `restore` option of another gives
// the tasks of the copy the recorded readings and serves them in the
// recorded order, with the events of the recording host. The first two
// programs also run in a copy with an empty log, and in a copy that
// abandons an order whose next task does not exist. A second BrowserKernel
// then follows the first while it runs, and in the last test it takes the
// place of the first at the seal of the log.
let readings: ReturnType<typeof compileSdkFixture>;
let order: ReturnType<typeof compileSdkFixture>;
let timers: ReturnType<typeof compileSdkFixture>;
let network: ReturnType<typeof compileSdkFixture>;
let follow: ReturnType<typeof compileSdkFixture>;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  readings = compileSdkFixture(new URL("../../../host/test/fixtures/machine-replication-readings.c", import.meta.url), [], { forkInstrument: true });
  order = compileSdkFixture(new URL("../../../host/test/fixtures/machine-replication-order.c", import.meta.url), [], { forkInstrument: true });
  timers = compileSdkFixture(new URL("../../../host/test/fixtures/machine-replication-timers.c", import.meta.url), [], { forkInstrument: true });
  network = compileSdkFixture(new URL("../../../host/test/fixtures/machine-replication-network.c", import.meta.url), [], { forkInstrument: true });
  follow = compileSdkFixture(new URL("../../../host/test/fixtures/machine-replication-follow.c", import.meta.url), [], { forkInstrument: true });
});
test.afterAll(() => {
  readings?.cleanup();
  order?.cleanup();
  timers?.cleanup();
  network?.cleanup();
  follow?.cleanup();
});

interface Program {
  name: string;
  fixture: () => ReturnType<typeof compileSdkFixture>;
  recorded: RegExp;
  /** The host of the recording machine answers the program over its network. */
  network?: true;
  withEmptyLog?: { output: RegExp; status: number; diverges: boolean };
  abandoned?: { output: RegExp; status: number };
}

const programs: Program[] = [
  {
    name: "give the tasks of a copy the clock readings and random bytes the machine recorded",
    fixture: () => readings,
    recorded: /^\d+\n\d+\n[0-9a-f]{16}\n[0-9a-f]{16}\n$/,
    withEmptyLog: { output: /^$/, status: 1, diverges: true },
    abandoned: { output: /^$/, status: 1 },
  },
  {
    name: "serve the tasks of a copy in the order the machine recorded",
    fixture: () => order,
    recorded: /^(?=.*ab)(?=.*ba)[ab]{4000}\n$/,
    withEmptyLog: { output: /^[ab]{4000}\n$/, status: 0, diverges: false },
    abandoned: { output: /^[ab]{4000}\n$/, status: 0 },
  },
  {
    name: "end the waits of a copy in the order in which the timers of the machine ended them",
    fixture: () => timers,
    recorded: /^(?=.*a)(?=.*b)(?=.*c)(?=.*d)[abcd]{160}\n$/,
  },
  {
    name: "give a copy the bytes and the requests that the network of the machine gave",
    fixture: () => network,
    recorded: /^[0-9a-z]+\n(\/[0-9a-z]+\n){4}$/,
    network: true,
  },
];

for (const program of programs) for (const kind of ["with direct syscalls on", "with direct syscalls off"] as const) {
  test(`${program.name} ${kind}`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.mkdir("/tmp", 0o1777);
    image.writeFile("/bin/probe", readFileSync(program.fixture().programPath), 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__replication_kernel", route => route.fulfill({ body: Buffer.from(kernelBytes) }));
    await page.route("**/__replication_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/browser-kernel-host.ts", import.meta.url));
    try {
      const result = await page.evaluate(async ({ url, directSyscalls, network, logOnly }) => {
        const { BrowserKernel } = await import(/* @vite-ignore */ url);
        const state = {
          first: "", second: "", third: "", fourth: "", stderr: "", notRecording: "", pid: 0,
          statuses: [] as number[], divergences: [] as unknown[], diagnostics: [] as unknown[],
          answers: [] as (string | undefined)[], sent: "",
        };
        const probe: { kernels: { destroy(): Promise<void> }[] } = { kernels: [] };
        (globalThis as any).__replicationProbe = probe;
        const kernelWasm = await (await fetch("/__replication_kernel")).arrayBuffer();
        const vfsImage = new Uint8Array(await (await fetch("/__replication_image")).arrayBuffer());
        const line = new TextEncoder().encode("foo\n");
        let exited!: (status: number) => void;
        const start = async (output: "first" | "second" | "third" | "fourth", options: object) => {
          const kernel = new BrowserKernel({ kernelOwnedFs: true, directSyscalls, ...options,
            onStdout: (data: Uint8Array) => { state[output] += new TextDecoder().decode(data); },
            onStderr: (data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
            onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
            onProcessEvent: (event: { kind: string; pid: number; exitStatus?: number }) => {
              if (event.kind === "exit" && event.pid === state.pid) exited(event.exitStatus!);
            },
          });
          probe.kernels.push(kernel);
          await kernel.initFromImage({ kernelWasm, vfsImage: vfsImage.slice() });
          return kernel;
        };
        const source = await start("first", { replication: "record" });
        let exit = new Promise<number>(resolve => { exited = resolve; });
        const { pid } = await source.spawnFromVfs("/bin/probe", ["probe"], { uid: 1000, gid: 1000 });
        state.pid = pid;
        while (!state.first.includes("ready")) await new Promise(resolve => setTimeout(resolve, 5));
        await source.freeze(20_000);
        await source.drainReplicationLog();
        const checkpoint = await source.checkpoint();
        await source.thaw();
        if (network) {
          const [answer, ...paths] = Array.from({ length: 5 }, () => Math.random().toString(36).slice(2));
          const read = async (readable: ReadableStream<Uint8Array>) => {
            let text = "";
            const reader = readable.getReader();
            for (let piece = await reader.read(); !piece.done; piece = await reader.read()) text += new TextDecoder().decode(piece.value);
            return text;
          };
          const send = async (writable: WritableStream<Uint8Array>, text: string) => {
            const writer = writable.getWriter();
            await writer.write(new TextEncoder().encode(text));
            await writer.close();
          };
          let asked: Promise<string> | undefined;
          const service = await source.serveHostTcp("192.0.2.1", 7031, (connection: { readable: ReadableStream<Uint8Array>; writable: WritableStream<Uint8Array> }) => {
            asked = read(connection.readable).then(async (text) => { await send(connection.writable, answer!); return text; });
          });
          const listening = source.whenListening(7032);
          source.appendStdinData(pid, line);
          await listening;
          state.answers.push(await asked);
          for (const [turn, path] of paths.entries()) {
            if (turn % 2 === 1) {
              const response = await source.fetchInKernel(7032, { method: "GET", url: `/${path}`, headers: {} });
              state.answers.push(new TextDecoder().decode(response.body));
              continue;
            }
            const connection = await source.connectToGuest(7032);
            await send(connection.writable, `GET /${path} HTTP/1.1\r\n\r\n`);
            state.answers.push((await read(connection.readable)).split("\r\n\r\n")[1]);
          }
          service.close();
          await service.closed;
          state.sent = `${answer}\n${paths.map((path) => `/${path}\n`).join("")}`;
        } else {
          source.appendStdinData(pid, line);
        }
        state.statuses.push(await exit);
        const log = await source.drainReplicationLog();
        await source.destroy();
        await new Promise(resolve => setTimeout(resolve, 1100));
        const dispatchOfNoTask = new Uint8Array([3, 0xe7, 3, 0, 0, 0xe7, 3, 0, 0]);
        const copies = [["second", log], ["third", new Uint8Array(0)], ["fourth", dispatchOfNoTask]] as const;
        for (const [output, replicationLog] of logOnly ? copies.slice(0, 1) : copies) {
          exit = new Promise<number>(resolve => { exited = resolve; });
          const target = await start(output, { restore: { checkpoint, timeoutMs: 20_000, replicationLog } });
          await target.drainReplicationLog().catch((error: Error) => { state.notRecording = error.message; });
          await target.thaw();
          if (output === "fourth") await target.abandonReplicationOrder();
          // A copy that follows a log gets the input of the recording machine.
          if (output !== "second") target.appendStdinData(pid, line);
          state.statuses.push(await exit);
          state.divergences.push(await target.replicationDivergence());
          await target.destroy();
        }
        probe.kernels.length = 0;
        return state;
      }, {
        url: new URL(`/@fs${module}`, baseURL).href, directSyscalls: kind === "with direct syscalls on",
        network: program.network === true, logOnly: program.withEmptyLog === undefined,
      });
      expect(result.stderr).toBe("");
      expect(result.diagnostics).toEqual([]);
      expect(result.notRecording).toContain("the machine does not record a replication log");
      const recorded = result.first.slice("ready\n".length);
      expect(recorded).toMatch(program.recorded);
      expect(result.second).toBe(recorded);
      if (program.network) {
        expect(recorded).toBe(result.sent);
        expect(result.answers).toEqual(["foo", ...recorded.split("\n").slice(1, 5)]);
      }
      if (program.withEmptyLog === undefined || program.abandoned === undefined) {
        expect(result.statuses).toEqual([0, 0]);
        expect(result.divergences).toEqual([null]);
      } else {
        expect(result.third).toMatch(program.withEmptyLog.output);
        expect(result.fourth).toMatch(program.abandoned.output);
        expect(result.statuses).toEqual([0, 0, program.withEmptyLog.status, program.abandoned.status]);
        expect(result.divergences).toEqual([
          null, program.withEmptyLog.diverges ? { pid: result.pid, tid: result.pid } : null, { pid: 999, tid: 999 },
        ]);
      }
    } finally {
      await page.evaluate(async () => {
        for (const kernel of (globalThis as any).__replicationProbe?.kernels ?? []) await kernel.destroy();
      });
    }
    expect(errors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
  });
}

for (const kind of ["with direct syscalls on", "with direct syscalls off"] as const) {
  test(`let a second host follow the machine while it runs ${kind}`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.mkdir("/tmp", 0o1777);
    image.writeFile("/bin/probe", readFileSync(follow.programPath), 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__replication_kernel", route => route.fulfill({ body: Buffer.from(kernelBytes) }));
    await page.route("**/__replication_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/browser-kernel-host.ts", import.meta.url));
    try {
      const result = await page.evaluate(async ({ url, directSyscalls }) => {
        const { BrowserKernel } = await import(/* @vite-ignore */ url);
        const state = {
          first: "", second: "", stderr: "", rounds: [] as [string, string][], statuses: [] as number[],
          busy: "", failure: "", divergence: undefined as unknown, diagnostics: [] as unknown[],
        };
        const probe: { kernels: { destroy(): Promise<void> }[] } = { kernels: [] };
        (globalThis as any).__replicationProbe = probe;
        const kernelWasm = await (await fetch("/__replication_kernel")).arrayBuffer();
        const vfsImage = new Uint8Array(await (await fetch("/__replication_image")).arrayBuffer());
        const line = new TextEncoder().encode("foo\n");
        let pid = 0;
        let told = () => {};
        const lines = async (output: "first" | "second", count: number) => {
          while (state[output].split("\n").length <= count) await new Promise<void>(resolve => { told = resolve; });
        };
        const start = async (output: "first" | "second", options: object) => {
          let exited!: (status: number) => void;
          const exit = new Promise<number>(resolve => { exited = resolve; });
          const kernel = new BrowserKernel({ kernelOwnedFs: true, directSyscalls, ...options,
            onStdout: (data: Uint8Array) => {
              state[output] += new TextDecoder().decode(data);
              told();
            },
            onStderr: (data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
            onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
            onProcessEvent: (event: { kind: string; pid: number; exitStatus?: number }) => {
              if (event.kind === "exit" && event.pid === pid) exited(event.exitStatus!);
            },
          });
          probe.kernels.push(kernel);
          await kernel.initFromImage({ kernelWasm, vfsImage: vfsImage.slice() });
          return { kernel, exit };
        };
        const source = await start("first", { replication: "record" });
        ({ pid } = await source.kernel.spawnFromVfs("/bin/probe", ["probe"], { uid: 1000, gid: 1000 }));
        await lines("first", 1);
        await source.kernel.freeze(20_000);
        await source.kernel.drainReplicationLog();
        const checkpoint = await source.kernel.checkpoint();
        const kept: Uint8Array[] = [];
        let give = (log: Uint8Array) => { kept.push(log); };
        await source.kernel.streamReplicationLog((log: Uint8Array) => give(log), (error: Error) => { state.failure = error.message; });
        await source.kernel.thaw();

        const target = await start("second", { restore: { checkpoint, timeoutMs: 20_000, replicationFollows: true } });
        await target.kernel.thaw();
        await target.kernel.enumProcs().catch((error: Error) => { state.busy = error.message; });
        let fed = Promise.resolve();
        give = (log) => { fed = fed.then(() => target.kernel.feedReplicationLog(log)); };
        kept.forEach(give);
        for (let round = 1; round <= 4; round++) {
          source.kernel.appendStdinData(pid, line);
          await lines("first", round + 1);
          await lines("second", round);
          state.rounds.push([state.first.slice("ready\n".length), state.second]);
        }
        state.statuses.push(await source.exit, await target.exit);
        await fed;
        state.divergence = await target.kernel.replicationDivergence();
        await source.kernel.streamReplicationLog();
        await target.kernel.destroy();
        await source.kernel.destroy();
        probe.kernels.length = 0;
        return state;
      }, { url: new URL(`/@fs${module}`, baseURL).href, directSyscalls: kind === "with direct syscalls on" });
      expect(result.stderr).toBe("");
      expect(result.diagnostics).toEqual([]);
      expect(result.failure).toBe("");
      expect(result.busy).toContain("errno 16");
      expect(result.rounds).toHaveLength(4);
      for (const [recorded, followed] of result.rounds) expect(followed).toBe(recorded);
      expect(result.second).toMatch(/^(\d+\.\d{9} [0-9a-f]{16} \d+\.\d{9}\n){4}$/);
      expect(result.statuses).toEqual([0, 0]);
      expect(result.divergence).toBeNull();
    } finally {
      await page.evaluate(async () => {
        for (const kernel of (globalThis as any).__replicationProbe?.kernels ?? []) await kernel.destroy();
      });
    }
    expect(errors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
  });
}

for (const kind of ["with direct syscalls on", "with direct syscalls off"] as const) {
  test(`let the copy take the place of the machine at the seal of its log ${kind}`, async ({ page, baseURL }) => {
    test.setTimeout(120_000);
    const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
    const image = KandeloImageFs.create();
    image.mkdir("/bin", 0o755);
    image.mkdir("/tmp", 0o1777);
    image.writeFile("/bin/probe", readFileSync(follow.programPath), 0o755);
    const imageBytes = await image.saveImage();
    await page.route("**/__replication_kernel", route => route.fulfill({ body: Buffer.from(kernelBytes) }));
    await page.route("**/__replication_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    const errors: string[] = [];
    page.on("pageerror", error => errors.push(error.message));
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const module = fileURLToPath(new URL("../../../host/src/browser-kernel-host.ts", import.meta.url));
    const digest = fileURLToPath(new URL("../../../host/src/migration/digest.ts", import.meta.url));
    try {
      const result = await page.evaluate(async ({ url, digestUrl, directSyscalls }) => {
        const { BrowserKernel } = await import(/* @vite-ignore */ url);
        const { differingRegions, machineDigest } = await import(/* @vite-ignore */ digestUrl);
        const state = {
          first: "", second: "", stderr: "", status: -1, pid: 0, diagnostics: [] as unknown[],
          failures: [] as string[], regions: [] as string[], differing: undefined as unknown,
          divergence: undefined as unknown,
        };
        const probe: { kernels: { destroy(): Promise<void> }[] } = { kernels: [] };
        (globalThis as any).__replicationProbe = probe;
        const kernelWasm = await (await fetch("/__replication_kernel")).arrayBuffer();
        const vfsImage = new Uint8Array(await (await fetch("/__replication_image")).arrayBuffer());
        const line = new TextEncoder().encode("foo\n");
        let told = () => {};
        const lines = async (output: "first" | "second", count: number) => {
          while (state[output].split("\n").length <= count) await new Promise<void>(resolve => { told = resolve; });
        };
        const failure = (error: Error) => { state.failures.push(error.message); };
        const start = async (output: "first" | "second", options: object) => {
          let exited!: (status: number) => void;
          const exit = new Promise<number>(resolve => { exited = resolve; });
          const kernel = new BrowserKernel({ kernelOwnedFs: true, directSyscalls, ...options,
            onStdout: (data: Uint8Array) => {
              state[output] += new TextDecoder().decode(data);
              told();
            },
            onStderr: (data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
            onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
            onProcessEvent: (event: { kind: string; pid: number; exitStatus?: number }) => {
              if (event.kind === "exit" && event.pid === state.pid) exited(event.exitStatus!);
            },
          });
          probe.kernels.push(kernel);
          await kernel.initFromImage({ kernelWasm, vfsImage: vfsImage.slice() });
          return { kernel, exit };
        };
        const source = await start("first", { replication: "record" });
        const { pid } = await source.kernel.spawnFromVfs("/bin/probe", ["probe"], { uid: 1000, gid: 1000 });
        state.pid = pid;
        await lines("first", 1);
        await source.kernel.sealReplicationLog().catch(failure);
        await source.kernel.freeze(20_000);
        await source.kernel.drainReplicationLog();
        const checkpoint = await source.kernel.checkpoint();
        const kept: Uint8Array[] = [];
        let give = (log: Uint8Array) => { kept.push(log); };
        await source.kernel.streamReplicationLog((log: Uint8Array) => give(log), failure);
        await source.kernel.thaw();

        const target = await start("second", { restore: { checkpoint, timeoutMs: 20_000, replicationFollows: true } });
        await target.kernel.thaw();
        let fed = Promise.resolve();
        give = (log) => { fed = fed.then(() => target.kernel.feedReplicationLog(log)); };
        kept.forEach(give);
        for (let round = 1; round <= 2; round++) {
          source.kernel.appendStdinData(pid, line);
          await lines("first", round + 1);
          await lines("second", round);
          // The copy freezes and thaws where the machine does.
          await source.kernel.freeze(20_000);
          await source.kernel.thaw();
        }
        await target.kernel.takeOverReplication(50).catch(failure);

        await source.kernel.freeze(20_000);
        give(await source.kernel.sealReplicationLog());
        await source.kernel.sealReplicationLog().catch(failure);
        const sealed = await machineDigest(await source.kernel.checkpoint());
        await fed;
        await target.kernel.takeOverReplication(20_000);
        state.divergence = await target.kernel.replicationDivergence();
        state.differing = differingRegions(sealed, await machineDigest(await target.kernel.checkpoint()));
        state.regions = sealed.map(({ region }: { region: string }) => region);
        await target.kernel.takeOverReplication(20_000).catch(failure);

        await target.kernel.thaw();
        for (let round = 3; round <= 4; round++) {
          target.kernel.appendStdinData(pid, line);
          await lines("second", round);
        }
        state.status = await target.exit;
        await target.kernel.drainReplicationLog().catch(failure);
        await target.kernel.destroy();
        await source.kernel.destroy();
        probe.kernels.length = 0;
        return state;
      }, {
        url: new URL(`/@fs${module}`, baseURL).href, digestUrl: new URL(`/@fs${digest}`, baseURL).href,
        directSyscalls: kind === "with direct syscalls on",
      });
      expect(result.stderr).toBe("");
      expect(result.diagnostics).toEqual([]);
      expect(result.failures).toEqual([
        expect.stringContaining("the machine is not frozen"),
        expect.stringContaining("the copy did not reach the seal of its replication log in time"),
        expect.stringContaining("its log has ended"),
        expect.stringContaining("the machine does not replay a replication log"),
        expect.stringContaining("the machine does not record a replication log"),
      ]);
      expect(result.divergence).toBeNull();
      expect(result.differing).toEqual([]);
      expect(result.regions).toEqual([`process:${result.pid}`]);
      expect(result.second).toMatch(/^(\d+\.\d{9} [0-9a-f]{16} \d+\.\d{9}\n){4}$/);
      const lines = result.second.trimEnd().split("\n");
      expect(lines.slice(0, 2).join("\n")).toBe(result.first.slice("ready\n".length).trimEnd());
      const monotonic = lines.map((printed) => Number(printed.split(" ")[2]));
      expect(monotonic[2]).toBeGreaterThan(monotonic[1]!);
      expect(monotonic[3]).toBeGreaterThan(monotonic[2]!);
      expect(result.status).toBe(0);
    } finally {
      await page.evaluate(async () => {
        for (const kernel of (globalThis as any).__replicationProbe?.kernels ?? []) await kernel.destroy();
      });
    }
    expect(errors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
  });
}
