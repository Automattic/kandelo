/**
 * Chunked upstream dEQP (GLES2 or EGL) in one headless browser engine.
 *
 * Run through scripts/run-graphics-cts.sh, which plans the chunks
 * (tests/graphics/cts-run.mjs plan), selects the Playwright project and
 * summarizes the per-chunk results. Each chunk is its own Playwright test
 * and page: a page crash loses at most that chunk. Inside a chunk, a guest
 * crash or deadline is attributed to the open case and the chunk resumes
 * after it in a fresh kernel. Upstream outcomes are recorded verbatim; this
 * test fails only when its own evidence cannot be written.
 *
 * Each chunk (Rust GPU slice 6 ruling H8) boots a kgpu display computer
 * (`displayPort`, as kgpu-egl-gbm.spec.ts boots) with the GPU worker's executor, so dEQP's GBM
 * windows are kgpu BOs; the page attaches the display sink to a canvas,
 * which shows nothing unless a case scans a buffer out. It launches the
 * ordinary executable's path into a memory group that has the GPU: the kernel runs the package's grouped
 * output that the guest image holds for it (tests/graphics/cts-guest.ts).
 * A launched process that is not a group participant is an
 * infrastructure error: its chunk is Missing and this test fails.
 */
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import type { Page } from "@playwright/test";
import { test } from "../playwright-test";
import { chunkFileName } from "../../../tests/graphics/cts-plan.mjs";
import { runChunk } from "../../../tests/graphics/cts-accounting.mjs";
import { ctsAttemptCeilingMs, ctsChunkTimeoutMs, ctsDeadlineConfig, CtsHostDeadlineError, MAX_TIMER_MS,
  withCtsHostDeadline, watchCtsPageLiveness } from "../../../tests/graphics/cts-progress.mjs";
import { assertCtsGroupParticipant, buildCtsGuest, ctsArguments, ctsCaselist, ctsCaselistArguments,
  ctsCaselistExportPath, CTS_CASELIST_PATH, CTS_KGPU_GROUP_PAGES, CTS_QPA_MAX_BYTES, CTS_QPA_PATH, type CtsGuest } from "../../../tests/graphics/cts-guest";
import { internals } from "../../../host/src/owner/internals";

const planPath = process.env.KANDELO_CTS_PLAN, outDir = process.env.KANDELO_CTS_OUT;
if (!planPath || !outDir) throw new Error("KANDELO_CTS_PLAN and KANDELO_CTS_OUT are set by scripts/run-graphics-cts.sh");
const plan = JSON.parse(readFileSync(planPath, "utf8"));
const maxAttempts = Number(process.env.KANDELO_CTS_MAX_ATTEMPTS ?? 8);
const deadlines = ctsDeadlineConfig();
// Read once, so a bad KANDELO_CTS_KGPU_SURFACE fails before any chunk.
const args = ctsArguments(plan.suite);
let guestPromise: Promise<CtsGuest> | undefined;

/** Serve the guest to the page, collect its errors, and open the page
 * the kernel boots in. */
async function openCtsPage(page: Page, guest: CtsGuest, baseURL: string) {
  const kernelUrl = new URL("/__cts_suite_kernel", baseURL).href;
  const imageUrl = new URL("/__cts_suite_image", baseURL).href;
  const executorUrl = new URL("/__cts_suite_gpu_executor.wasm", baseURL).href;
  await page.route(kernelUrl, route => route.fulfill({ body: Buffer.from(guest.kernel) }));
  await page.route(imageUrl, route => route.fulfill({ body: Buffer.from(guest.image) }));
  await page.route(executorUrl, route => route.fulfill({ body: Buffer.from(guest.gpuExecutor),
    contentType: "application/wasm" }));
  const pageErrors: string[] = [], consoleErrors: string[] = [];
  page.on("pageerror", error => { if (pageErrors.length < 256) pageErrors.push(error.message.slice(0, 4096)); });
  page.on("console", message => {
    if (message.type() === "error" && consoleErrors.length < 256) consoleErrors.push(message.text().slice(0, 4096));
  });
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const moduleUrl = new URL(`/@fs${fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url))}`, baseURL).href;
  const progressUrl = new URL(`/@fs${fileURLToPath(new URL("../../../tests/graphics/cts-progress.mjs", import.meta.url))}`, baseURL).href;
  const sinkUrl = new URL(`/@fs${fileURLToPath(new URL("../../../host/src/kgpu/display-sink.ts", import.meta.url))}`, baseURL).href;
  return { urls: { moduleUrl, progressUrl, sinkUrl, kernelUrl, imageUrl, executorUrl }, pageErrors, consoleErrors };
}

/** Boot a kgpu display computer from the guest and launch `path` grouped,
 * in the page. Returns the group's admission right after the launch,
 * while dEQP starts: copied scalars only. Leaves the kernel, display and
 * run state on the page's global scope for the waits and teardown. */
async function launchInPage({ moduleUrl, progressUrl, deadlines, kernelUrl, imageUrl, path, args, caselist,
    caselistPath, executorUrl, groupPages, sinkUrl }: {
  moduleUrl: string; progressUrl: string; deadlines: unknown; kernelUrl: string; imageUrl: string; path: string;
  args: string[]; caselist: number[] | null; caselistPath: string; executorUrl: string; groupPages: number;
  sinkUrl: string;
}) {
  const scope = globalThis as any;
  const { CaseProgress } = await import(progressUrl);
  const progress = new CaseProgress(deadlines), decoder = new TextDecoder();
  const state = { exit: null as number | null, error: null as string | null, diagnostics: [] as unknown[],
    output: "", outputBytes: 0, progress };
  scope.__ctsSuiteState = state;
  const append = (bytes: Uint8Array) => {
    state.outputBytes += bytes.byteLength;
    const text = decoder.decode(bytes, { stream: true });
    progress.feed(text);
    if (state.output.length < 65536) state.output += text.slice(0, 65536 - state.output.length);
  };
  const { BrowserComputer } = await import(moduleUrl);
  // The grouped executable needs the memory group, and the driver
  // needs the GPU worker's executor (without it kgpu context creation
  // answers ENODEV). The GPU worker presents through the page's sink.
  const { attachKgpuDisplaySink } = await import(sinkUrl);
  const canvas = document.createElement("canvas");
  document.body.replaceChildren(canvas);
  const channel = new MessageChannel();
  scope.__ctsSuiteDisplay = { detach: attachKgpuDisplaySink(canvas, channel.port2), channel };
  const kernel = new BrowserComputer({
    maxWorkers: 4,
    onStdout: (_pid: number, data: Uint8Array) => append(data),
    onStderr: (_pid: number, data: Uint8Array) => append(data),
    onHostDiagnostic: (diagnostic: { source?: string; message?: string }) => {
      if (state.diagnostics.length < 64) state.diagnostics.push(diagnostic);
    },
  }, {
    gpuExecutorUrl: executorUrl,
    displayPort: channel.port1,
  });
  scope.__ctsSuiteKernel = kernel;
  await kernel.start({
    from: new Uint8Array(await (await fetch(imageUrl)).arrayBuffer()),
    kernel: await (await fetch(kernelUrl)).arrayBuffer(),
  });
  if (caselist) await kernel.writeFileToVfs(caselistPath, new Uint8Array(caselist), 0o644);
  const child = await internals(kernel).spawn(path, args, { env: [], uid: 1000, gid: 1000, groups: [23, 44],
    memoryGroup: { create: { memoryBytes: groupPages * 65536, gpu: true } } });
  child.exit.then((code: number) => { state.exit = code; }, (error: unknown) => { state.error = String(error); });
  // The group's admission right after the launch, while dEQP starts:
  // copied scalars only (review focus 5).
  const [usage] = await internals(kernel).getMemoryGroupUsage();
  return { usage: usage ? { admission: { processes: usage.admission.processes } } : null };
}

/** Destroy the page's kernel and display, and return the run state. */
async function teardownInPage() {
  const scope = globalThis as any;
  try {
    await Promise.race([scope.__ctsSuiteKernel?.destroy(),
      new Promise<never>((_, reject) => setTimeout(() => reject(new Error("kernel destroy timed out")), 30_000))]);
  } catch (error) { scope.__ctsSuiteState.destroyError = String(error); }
  finally {
    scope.__ctsSuiteKernel = null;
    const display = scope.__ctsSuiteDisplay;
    scope.__ctsSuiteDisplay = null;
    if (display) {
      display.detach();
      display.channel.port1.close();
      display.channel.port2.close();
    }
  }
  const { progress, ...state } = scope.__ctsSuiteState;
  return { ...state, progress: progress.snapshot() };
}

test.use({ headless: true, serviceWorkers: "block" });
test.describe.configure({ mode: "default", retries: 0 });

// A case-list plan (tests/graphics/cts-run.mjs caselist) has no chunks: it
// asks the executable for the cases it registers, on the same computer a
// run uses, and writes <engine>/caselist.txt for the inventory step.
if (plan.mode === "caselist") {
  test("caselist", async ({ page, browser, browserName, baseURL }) => {
    const enumerationMs = 600_000;
    test.setTimeout(deadlines.startupMs + enumerationMs + 180_000);
    const guest = await buildCtsGuest(plan.suite);
    const engineDir = resolve(outDir, browserName);
    mkdirSync(engineDir, { recursive: true });
    const { urls, pageErrors, consoleErrors } = await openCtsPage(page, guest, baseURL!);
    const caselistArgs = ctsCaselistArguments(plan.suite, undefined, plan.subtree);
    const launch = await withCtsHostDeadline(page.evaluate(launchInPage, { ...urls, deadlines, path: guest.guestPath,
      args: caselistArgs, caselist: null, caselistPath: CTS_CASELIST_PATH, groupPages: CTS_KGPU_GROUP_PAGES }),
    deadlines.startupMs + 60_000, "setup");
    assertCtsGroupParticipant(launch.usage);
    const settled = await page.waitForFunction(() => {
      const state = (globalThis as any).__ctsSuiteState;
      return state && (state.exit !== null || state.error !== null) ? { exit: state.exit, error: state.error } : false;
    }, undefined, { timeout: enumerationMs, polling: 250 });
    const outcome = await settled.jsonValue() as { exit: number | null; error: string | null };
    let list: string | null = null, readError: string | null = null;
    try {
      list = await withCtsHostDeadline(page.evaluate(async path => {
        const bytes: Uint8Array | null = await (globalThis as any).__ctsSuiteKernel.readFileFromVfs(path);
        return bytes ? new TextDecoder().decode(bytes) : null;
      }, ctsCaselistExportPath(plan.suite)), 35_000, "case list read");
    } catch (error) {
      if (error instanceof CtsHostDeadlineError) throw error;
      readError = String(error);
    }
    const state = await withCtsHostDeadline(page.evaluate(teardownInPage), 35_000, "kernel teardown");
    writeFileSync(join(engineDir, "caselist.json"), JSON.stringify({ engine: browserName, version: browser.version(),
      suite: plan.suite, args: caselistArgs, artifacts: guest.artifacts, outcome, readError,
      output: state?.output ?? "", diagnostics: state?.diagnostics ?? [], pageErrors, consoleErrors }) + "\n");
    if (outcome.exit !== 0 || list === null) {
      // What the executable wrote before it stopped, for finding the group
      // it stopped in; never an inventory.
      if (list !== null) writeFileSync(join(engineDir, "caselist.partial.txt"), list);
      throw new Error(`${plan.suite} case-list run exited ${outcome.exit ?? outcome.error}`
        + `${readError ? ` (${readError})` : ""}; see ${join(engineDir, "caselist.json")}`);
    }
    writeFileSync(join(engineDir, "caselist.txt"), list);
  });
}

for (const chunk of plan.chunks) {
  test(chunk.id, async ({ page, browser, browserName, baseURL }, testInfo) => {
    // Each attempt's deadline follows dEQP's case lines on stdout
    // (tests/graphics/cts-progress.mjs); the ceiling bounds an attempt in
    // which every case used its whole per-case limit.
    const ceiling = ctsAttemptCeilingMs(chunk.cases.length, deadlines);
    // Bounded: an unbounded product of a long ceiling and many attempts
    // overflowed the timer and timed the chunk out at once.
    test.setTimeout(ctsChunkTimeoutMs(chunk.cases.length, deadlines, maxAttempts));
    const guest = await (guestPromise ??= buildCtsGuest(plan.suite));
    const engineDir = resolve(outDir, browserName), qpaDir = join(engineDir, "qpa");
    mkdirSync(qpaDir, { recursive: true });
    const { urls, pageErrors, consoleErrors } = await openCtsPage(page, guest, baseURL!);

    // Set when a launch was not grouped; the chunk then ends (its cases
    // Missing) and the test fails once its evidence is written.
    let infrastructureError: Error | undefined;
    const result = await runChunk(chunk, async (cases: string[], attempt: number) => {
      const launch = await withCtsHostDeadline(page.evaluate(launchInPage, { ...urls, deadlines, path: guest.guestPath,
        args, caselist: [...ctsCaselist(cases)], caselistPath: CTS_CASELIST_PATH,
        groupPages: CTS_KGPU_GROUP_PAGES }), deadlines.startupMs + 60_000, "setup");
      try {
        assertCtsGroupParticipant(launch.usage);
      } catch (error) {
        infrastructureError = error as Error;
        throw error;
      }
      let outcome: Record<string, unknown>;
      const deadlineEvidence: unknown[] = [];
      const liveness = watchCtsPageLiveness(() => page.evaluate(() => true));
      try {
        // Settles on exit, error or a stalled case. The outer timeout only
        // guards a page that stops evaluating; it is never the case deadline.
        const settled = await Promise.race([page.waitForFunction(() => {
          const state = (globalThis as any).__ctsSuiteState;
          if (!state) return false;
          if (state.exit !== null || state.error !== null) return { exit: state.exit, error: state.error };
          return state.progress.expired() ? { stalled: state.progress.snapshot() } : false;
        }, undefined, { timeout: Math.min(ceiling + 60_000, MAX_TIMER_MS), polling: 250 }), liveness.failure]);
        const result = await withCtsHostDeadline(settled.jsonValue(), 30_000, "outcome snapshot") as {
          exit?: number | null; error?: string | null; stalled?: unknown };
        if (result.stalled) { outcome = { kind: "timeout" }; deadlineEvidence.push({ deadline: result.stalled }); }
        else outcome = result.error !== null && result.error !== undefined ? { kind: "error", message: result.error }
          : { kind: "exit", code: result.exit };
      } catch (error) {
        if (error instanceof CtsHostDeadlineError) throw error;
        if (page.isClosed()) throw error;
        outcome = { kind: "timeout" };
        deadlineEvidence.push({ deadline: "page did not settle within the attempt ceiling" });
      } finally {
        liveness.stop();
      }
      // The kernel stays alive across a deadline, so the open case's begin
      // marker is still readable before teardown.
      // Bounded so a wedged kernel cannot hold the page past its test.
      let qpa = "", qpaError: string | null = null;
      try {
        qpa = await withCtsHostDeadline(page.evaluate(async ({ qpaPath, maxBytes }) => {
          const kernel = (globalThis as any).__ctsSuiteKernel;
          const bytes: Uint8Array | null = kernel ? await Promise.race([kernel.readFileFromVfs(qpaPath),
            new Promise<never>((_, reject) => setTimeout(() => reject(new Error("QPA read timed out")), 30_000))]) : null;
          if (bytes && bytes.length > maxBytes) throw new Error(`CTS QPA exceeds ${maxBytes} bytes`);
          return bytes ? new TextDecoder().decode(bytes) : "";
        }, { qpaPath: CTS_QPA_PATH, maxBytes: CTS_QPA_MAX_BYTES }), 35_000, "QPA read");
      } catch (error) {
        if (error instanceof CtsHostDeadlineError) throw error;
        if (page.isClosed()) throw error;
        qpaError = String(error);
      }
      const state = await withCtsHostDeadline(page.evaluate(teardownInPage), 35_000, "kernel teardown");
      writeFileSync(join(qpaDir, `${chunkFileName(chunk.id)}.attempt${attempt}.qpa`), qpa);
      return { qpa, outcome, output: state?.output ?? "",
        diagnostics: [...(state?.diagnostics ?? []), { progress: state?.progress },
          ...(launch.usage ? [{ memoryGroupProcesses: launch.usage.admission.processes }] : []),
          ...deadlineEvidence, ...(qpaError ? [{ qpaError }] : []),
          ...(state?.destroyError ? [{ destroyError: state.destroyError }] : [])] };
    }, { maxAttempts }).catch(async error => {
      const errorsDir = join(engineDir, "runner-errors");
      mkdirSync(errorsDir, { recursive: true });
      const evidence = { chunk: chunk.id, cases: chunk.cases, engine: browserName,
        version: browser.version(), artifacts: guest.artifacts, error: String(error),
        phase: error instanceof CtsHostDeadlineError ? error.phase : undefined,
        cleanupErrors: [] as string[] };
      const errorPath = join(errorsDir, `${chunkFileName(chunk.id)}.json`);
      writeFileSync(errorPath, JSON.stringify(evidence) + "\n");
      if (error instanceof CtsHostDeadlineError) {
        try {
          await withCtsHostDeadline(page.context().close(), 30_000, "unresponsive context close");
        } catch (closeError) {
          evidence.cleanupErrors.push(String(closeError));
          try { await withCtsHostDeadline(browser.close(), 30_000, "unresponsive browser close"); }
          catch (browserError) { evidence.cleanupErrors.push(String(browserError)); }
          writeFileSync(errorPath, JSON.stringify(evidence) + "\n");
        }
      }
      // No case verdict is inferred from a lost page. The failed runner and
      // absent chunk record leave its cases Missing in the normal summary.
      throw error;
    });

    const record = { ...result, engine: browserName, version: browser.version(), suite: plan.suite,
      args, artifacts: guest.artifacts, pageErrors, consoleErrors };
    writeFileSync(join(engineDir, `${chunkFileName(chunk.id)}.json`), JSON.stringify(record) + "\n");
    if (infrastructureError) throw infrastructureError;
    const counts: Record<string, number> = {};
    for (const row of result.rows) counts[String(row.status)] = (counts[String(row.status)] ?? 0) + 1;
    testInfo.annotations.push({ type: "cts", description: JSON.stringify(counts) });
  });
}
