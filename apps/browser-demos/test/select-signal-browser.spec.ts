import { expect, test } from "../playwright-test";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "../../..");
const browserKernelPath = resolve(repoRoot, "host/src/owner/browser/computer.ts");
// The Rust image writer. Its wasm arrives as bytes from Node, the shape the
// program fixtures already use; the bridge no longer imports node builtins,
// so a page can transform it like any other module.
const imageFsModulePath = resolve(repoRoot, "images/vfs/lib/kandelo-image-fs.ts");
const imageModuleWasmPath = resolve(repoRoot, "local-binaries/kandelo_image_module32.wasm");
const fixturePaths = {
  wasm32: resolve(repoRoot, "examples/select_signal_test.wasm"),
  wasm64: resolve(repoRoot, "examples/select_signal_test.wasm64.wasm"),
};

test.use({ trace: "retain-on-failure" });

test("BrowserComputer runs the ppoll/pselect signal matrix and wait4 rejection", async ({
  browserName,
  browser,
  page,
  baseURL,
}, testInfo) => {
  test.setTimeout(180_000);
  const diagnostics: string[] = [];
  const record = (message: string) => diagnostics.push(`${Date.now()} ${message}`);
  page.on("console", (message) => record(`console ${message.type()}: ${message.text()}`));
  page.on("pageerror", (error) => record(`pageerror: ${error.stack ?? error.message}`));
  page.on("crash", () => record("page crash"));
  page.on("close", () => record("page close"));
  const disconnected = () => record("browser disconnected");
  browser.on("disconnected", disconnected);
  expect(baseURL).toBeTruthy();
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);

  const result = await page.evaluate(
    async ({ browserKernelUrl, imageFsModuleUrl, imageModuleBytes, wasm32Bytes, wasm64Bytes }) => {
      const { BrowserComputer } = await import(
        /* @vite-ignore */ browserKernelUrl
      );
      const { KandeloImageFs } = await import(
        /* @vite-ignore */ imageFsModuleUrl
      );
      const decoder = new TextDecoder();
      const pendingMarker = "TASK16_GATE=";
      const restartMarker = "TASK16_RESTART_GATE=";
      const timeoutMarker = "TASK16_TIMEOUT_GATE=";
      const blockedMarker = "TASK16_BLOCK\n";
      const sigalrm = 14;
      const sigterm = 15;

      const run = async (bytes: number[], arch: string) => {
        console.info(`select-signal ${arch}: start`);
        let stdout = "";
        let stderr = "";
        let markerBuffer = "";
        let pid: number | undefined;
        let resolvePid!: () => void;
        const pidReady = new Promise<void>((resolve) => { resolvePid = resolve; });
        let pendingSignals = 0;
        let blockedSignals = 0;
        let restartSignals = 0;
        let timeoutGates = 0;
        let injectionFailure: string | undefined;
        let injectionChain = Promise.resolve();

        const signal = (signum: number, kind: string) => {
          injectionChain = injectionChain.then(async () => {
            await pidReady;
            if (pid === undefined) {
              throw new Error(`${kind} arrived before BrowserComputer exposed pid`);
            }
            if (!(await kernel.signalProcess(pid, signum))) {
              throw new Error(`BrowserComputer rejected ${kind}`);
            }
          }).catch((error) => {
            injectionFailure =
              error instanceof Error ? error.message : String(error);
          });
        };

        const releaseGate = (
          rawAddress: string,
          signum: number | undefined,
          kind: string,
          delayMs = 0,
        ) => {
          injectionChain = injectionChain.then(async () => {
            await pidReady;
            if (pid === undefined) {
              throw new Error(`${kind} arrived before BrowserComputer exposed pid`);
            }
            if (delayMs > 0) {
              await new Promise((resolve) => setTimeout(resolve, delayMs));
            }
            const address = Number.parseInt(rawAddress, 10);
            if (!Number.isSafeInteger(address) || address < 0 || address % 4 !== 0) {
              throw new Error(`invalid BrowserComputer ${kind} gate ${rawAddress}`);
            }
            if (
              signum !== undefined &&
              !(await kernel.signalProcess(pid, signum))
            ) {
              throw new Error(`BrowserComputer rejected ${kind}`);
            }
            kernel.appendStdinData(pid, new TextEncoder().encode(`${address}\n`));
          }).catch((error) => {
            injectionFailure =
              error instanceof Error ? error.message : String(error);
          });
        };

        const parseMarkers = () => {
          for (;;) {
            const pendingAt = markerBuffer.indexOf(pendingMarker);
            const restartAt = markerBuffer.indexOf(restartMarker);
            const timeoutAt = markerBuffer.indexOf(timeoutMarker);
            const blockedAt = markerBuffer.indexOf(blockedMarker);
            const candidates = [
              [pendingAt, "pending"] as const,
              [restartAt, "restart"] as const,
              [timeoutAt, "timeout"] as const,
              [blockedAt, "blocked"] as const,
            ].filter(([at]) => at >= 0).sort(([left], [right]) => left - right);
            const next = candidates[0];
            if (!next) return;
            const [at, kind] = next;
            if (kind === "blocked") {
              markerBuffer = markerBuffer.slice(at + blockedMarker.length);
              blockedSignals += 1;
              setTimeout(() => signal(sigalrm, "blocked SIGALRM"), 50);
              continue;
            }
            const marker = kind === "restart"
              ? restartMarker
              : kind === "timeout"
                ? timeoutMarker
                : pendingMarker;
            const lineEnd = markerBuffer.indexOf("\n", at);
            if (lineEnd < 0) return;
            const rawAddress = markerBuffer.slice(at + marker.length, lineEnd);
            markerBuffer = markerBuffer.slice(lineEnd + 1);
            if (kind === "restart") {
              restartSignals += 1;
              releaseGate(
                rawAddress,
                sigterm,
                "restart-window SIGTERM",
                250,
              );
            } else if (kind === "timeout") {
              timeoutGates += 1;
              releaseGate(rawAddress, undefined, "timeout release", 250);
            } else {
              pendingSignals += 1;
              releaseGate(rawAddress, sigalrm, "pending SIGALRM");
            }
          }
        };

        const kernel = new BrowserComputer({
          maxWorkers: 4,
          onStdout: (_pid: number, data: Uint8Array) => {
            const text = decoder.decode(data, { stream: true });
            console.info(`select-signal ${arch}: stdout ${JSON.stringify(text)}`);
            stdout += text;
            markerBuffer += text;
            parseMarkers();
          },
          onStderr: (_pid: number, data: Uint8Array) => {
            const text = decoder.decode(data, { stream: true });
            console.error(`select-signal ${arch}: stderr ${JSON.stringify(text)}`);
            stderr += text;
          },
        });
        try {
          const image = KandeloImageFs.create(new Uint8Array(imageModuleBytes));
          await kernel.start({ from: await image.saveImage() });
          const exitCode = await kernel.spawn(
            new Uint8Array(bytes).buffer,
            ["select_signal_test", "--browser-gate"],
            { stdin: "open" },
          ).then(({ pid: startedPid, exit }) => {
            pid = startedPid;
            resolvePid();
            return exit;
          });
          console.info(`select-signal ${arch}: exit ${exitCode}`);
          await injectionChain;
          stdout += decoder.decode();
          stderr += decoder.decode();
          return {
            arch,
            exitCode,
            stdout,
            stderr,
            pendingSignals,
            blockedSignals,
            restartSignals,
            timeoutGates,
            injectionFailure,
          };
        } finally {
          await kernel.destroy();
          console.info(`select-signal ${arch}: destroyed`);
        }
      };

      const wasm32 = await run(wasm32Bytes, "wasm32");
      const memory64Supported = WebAssembly.validate(
        new Uint8Array(wasm64Bytes),
      );
      const wasm64 = memory64Supported
        ? await run(wasm64Bytes, "wasm64")
        : null;
      return { wasm32, wasm64, memory64Supported };
    },
    {
      browserKernelUrl: new URL(`/@fs/${browserKernelPath}`, baseURL).href,
      imageFsModuleUrl: new URL(`/@fs/${imageFsModulePath}`, baseURL).href,
      imageModuleBytes: Array.from(readFileSync(imageModuleWasmPath)),
      wasm32Bytes: Array.from(readFileSync(fixturePaths.wasm32)),
      wasm64Bytes: Array.from(readFileSync(fixturePaths.wasm64)),
    },
  ).finally(async () => {
    record(`evaluate settled: pageClosed=${page.isClosed()} browserConnected=${browser.isConnected()}`);
    browser.off("disconnected", disconnected);
    await testInfo.attach("select-signal-lifecycle", {
      body: diagnostics.join("\n"),
      contentType: "text/plain",
    });
  });

  const assertMatrix = (matrix: typeof result.wasm32) => {
    expect(matrix.injectionFailure).toBeUndefined();
    expect(matrix.exitCode, matrix.stderr).toBe(0);
    expect(matrix.pendingSignals).toBe(8);
    expect(matrix.blockedSignals).toBe(14);
    expect(matrix.restartSignals).toBe(1);
    expect(matrix.timeoutGates).toBe(2);
    expect(matrix.stdout).toContain(
      "PASS ppoll/pselect signal mask interruption matrix",
    );
    expect(matrix.stderr).toBe("");
  };

  assertMatrix(result.wasm32);
  // WebKit support depends on the bundled engine and fixture feature set.
  // Exercise the matrix whenever the actual module validates.
  if (browserName !== "webkit") expect(result.memory64Supported).toBe(true);
  if (result.memory64Supported) {
    expect(result.wasm64).not.toBeNull();
    assertMatrix(result.wasm64!);
  } else {
    expect(result.wasm64).toBeNull();
  }
});
