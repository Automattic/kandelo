import { expect, test, type Page } from "../playwright-test";
import { buildProgramsFixture, requireBuiltFixtures } from "./support/program-fixtures";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { initialAddressSpaceBytes } from "../../../host/test/support/program-layout";
import { buildVforkSideModuleFixture } from "../../../host/test/vfork-side-module-fixture";
import {
  parseMechanismTraceLine,
  partitionForkDispatches,
  requireCompleteVforkSequence,
  requireVforkStartFailureSequence,
  type MechanismTrace,
  type MechanismTraceRun,
} from "../../../host/test/vfork-mechanism-trace";

const __dirname = dirname(fileURLToPath(import.meta.url));
const browserKernelModulePath = resolve(
  __dirname,
  "../../../host/src/owner/browser/computer.ts",
);
// The Rust image writer. Its wasm is handed in as bytes from Node, the same
// shape the program fixtures already use -- the bridge stopped importing node
// builtins, so a page can transform it like any other module.
const imageFsModulePath = resolve(
  __dirname,
  "../../../images/vfs/lib/kandelo-image-fs.ts",
);
const imageModuleWasmPath = resolve(
  __dirname,
  "../../../local-binaries/kandelo_image_module32.wasm",
);
const lifecycleProgramPath = buildProgramsFixture("programs/wasm32/vfork-lifecycle.wasm");
const threadProgramPath = buildProgramsFixture("programs/wasm32/vfork-from-thread.wasm");
const futexProgramPath = buildProgramsFixture("programs/wasm32/vfork-futex.wasm");
const mappingsProgramPath = buildProgramsFixture("programs/wasm32/vfork-mappings.wasm");
const busyThreadsProgramPath = buildProgramsFixture("programs/wasm32/fork-while-threads-run.wasm");
const fatalProgramPath = buildProgramsFixture("programs/wasm32/vfork-fatal-lifecycle.wasm");
const externalSignalProgramPath = buildProgramsFixture("programs/wasm32/vfork-external-signal.wasm");
const stateProgramPath = buildProgramsFixture("programs/wasm32/vfork-posix-state.wasm");
const execChildPath = buildProgramsFixture("programs/wasm32/exec-child.wasm");
const ordinaryForkProgramPath = buildProgramsFixture("test-fixtures/wasm32/fork-memory-clone.wasm");

interface BrowserVforkResult {
  exitCode: number;
  stdout: string;
  stderr: string;
  diagnostics: Array<{
    pid?: number;
    status?: number;
    source: string;
    message: string;
  }>;
  processEvents: string[];
}

function expectOrdered(output: string, markers: readonly string[]): void {
  let previous = -1;
  for (const marker of markers) {
    const index = output.indexOf(marker);
    expect(index, `missing output marker ${marker}`).toBeGreaterThan(previous);
    previous = index;
  }
}

function captureRuntimeErrors(page: Page): string[] {
  const errors: string[] = [];
  page.on("pageerror", (error) => {
    errors.push(`pageerror: ${error.message}`);
  });
  page.on("console", (message) => {
    if (message.type() === "error") {
      errors.push(`console: ${message.text()}`);
    }
  });
  page.on("requestfailed", (request) => {
    errors.push(
      `requestfailed: ${request.url()} ${request.failure()?.errorText ?? "failed"}`,
    );
  });
  return errors;
}

async function runBrowserVforkFixture(
  page: Page,
  baseURL: string,
  fixturePath: string,
  execChildFixturePath?: string,
  maxProcessMemoryBytes?: number,
  fixtureArguments: string[] = ["vfork-browser-fixture"],
  sideModuleFixturePath?: string,
  enableMechanismTrace = false,
  injectWorkerStartFailure = false,
): Promise<BrowserVforkResult> {
  const asViteFsUrl = (path: string) => new URL(`/@fs/${path}`, baseURL).href;

  // The bare fixture page has no product favicon. Keep Chromium's unrelated
  // favicon 404 out of the runtime-error evidence collected below.
  await page.route("**/favicon.ico", (route) =>
    route.fulfill({ status: 204, body: "" }),
  );
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  return page.evaluate(
    async ({
      browserKernelModuleUrl,
      imageFsModuleUrl,
      imageModuleBytes,
      fixtureUrl,
      execChildFixtureUrl,
      sideModuleFixtureUrl,
      maxProcessMemoryBytes,
      fixtureArguments,
      enableMechanismTrace,
      injectWorkerStartFailure,
    }) => {
      // WHY: loading BrowserComputer first avoids racing two cold Vite imports
      // through the same host-runtime dependency graph.
      const { BrowserComputer } = await import(
        /* @vite-ignore */ browserKernelModuleUrl
      );
      const { KandeloImageFs } = await import(
        /* @vite-ignore */ imageFsModuleUrl
      );
      const decoder = new TextDecoder();
      let stdout = "";
      let stderr = "";
      const diagnostics: Array<{
        pid?: number;
        status?: number;
        source: string;
        message: string;
      }> = [];
      const processEvents: string[] = [];
      const kernel = new BrowserComputer({
        maxWorkers: 4,
        onStdout: (_pid: number, data: Uint8Array) => {
          stdout += decoder.decode(data);
        },
        onStderr: (_pid: number, data: Uint8Array) => {
          stderr += decoder.decode(data);
        },
        onHostDiagnostic: (diagnostic: {
          pid?: number;
          status?: number;
          source: string;
          message: string;
        }) => diagnostics.push(diagnostic),
      }, {
        enableSyscallLog: enableMechanismTrace,
        ...(injectWorkerStartFailure
          ? { env: ["KANDELO_TEST_VFORK_WORKER_START_FAILURE=once"] }
          : {}),
        ...(maxProcessMemoryBytes === undefined
          ? {}
          : { maxProcessMemoryBytes }),
        onProcessEvent: (event: { kind: string }) => {
          processEvents.push(event.kind);
        },
      });
      let initialized = false;

      try {
        const imageOwner = KandeloImageFs.create(new Uint8Array(imageModuleBytes));
        imageOwner.mkdir("/tmp", 0o755);
        if (execChildFixtureUrl) {
          const childResponse = await fetch(execChildFixtureUrl);
          if (!childResponse.ok) {
            throw new Error(
              `exec child fetch failed: ${childResponse.status} ${execChildFixtureUrl}`,
            );
          }
          imageOwner.mkdir("/bin", 0o755);
          imageOwner.createFileWithOwner(
            "/bin/vfork-exec-child",
            0o755,
            0,
            0,
            new Uint8Array(await childResponse.arrayBuffer()),
          );
        }
        if (sideModuleFixtureUrl) {
          const sideResponse = await fetch(sideModuleFixtureUrl);
          if (!sideResponse.ok) {
            throw new Error(
              `side module fetch failed: ${sideResponse.status} ${sideModuleFixtureUrl}`,
            );
          }
          imageOwner.mkdir("/lib", 0o755);
          imageOwner.createFileWithOwner(
            "/lib/libvfork-side.so",
            0o755,
            0,
            0,
            new Uint8Array(await sideResponse.arrayBuffer()),
          );
        }
        await kernel.start({ from: await imageOwner.saveImage() });
        initialized = true;

        const fixtureResponse = await fetch(fixtureUrl);
        if (!fixtureResponse.ok) {
          throw new Error(
            `fixture fetch failed: ${fixtureResponse.status} ${fixtureUrl}`,
          );
        }
        const exitCode = await (await kernel.spawn(
          await fixtureResponse.arrayBuffer(),
          fixtureArguments,
        )).exit;
        return {
          exitCode,
          stdout,
          stderr,
          diagnostics,
          processEvents,
        };
      } finally {
        if (initialized) await kernel.destroy();
      }
    },
    {
      browserKernelModuleUrl: asViteFsUrl(browserKernelModulePath),
      imageFsModuleUrl: asViteFsUrl(imageFsModulePath),
      imageModuleBytes: Array.from(readFileSync(imageModuleWasmPath)),
      fixtureUrl: asViteFsUrl(fixturePath),
      execChildFixtureUrl: execChildFixturePath
        ? asViteFsUrl(execChildFixturePath)
        : undefined,
      sideModuleFixtureUrl: sideModuleFixturePath
        ? asViteFsUrl(sideModuleFixturePath)
        : undefined,
      maxProcessMemoryBytes,
      fixtureArguments,
      enableMechanismTrace,
      injectWorkerStartFailure,
    },
  );
}

function captureMechanismTraces(page: Page): MechanismTrace[] {
  const traces: MechanismTrace[] = [];
  page.on("console", (message) => {
    const trace = parseMechanismTraceLine(message.text());
    if (trace) traces.push(trace);
  });
  return traces;
}

function browserTraceRun(
  name: string,
  traces: readonly MechanismTrace[],
  start: number,
  end: number,
): MechanismTraceRun {
  return { name, traces: traces.slice(start, end) };
}

function expectPrivatePreparationEvidence(preparation: MechanismTrace): void {
  expect(preparation.fields.get("mode"), preparation.line).toBe("1");
  expect(preparation.fields.get("memory_identity"), preparation.line).toBe("same");
  expect(preparation.fields.get("live_memory_delta"), preparation.line).toBe("0");
  expect(preparation.fields.get("alias_delta"), preparation.line).toBe("1");
  expect(preparation.fields.get("parent_channel"), preparation.line)
    .not.toBe(preparation.fields.get("child_channel"));
  expect(preparation.fields.get("owner_control"), preparation.line)
    .not.toBe(preparation.fields.get("child_prefix"));
  expect(preparation.fields.get("scratch"), preparation.line)
    .not.toBe(preparation.fields.get("owner_control"));
  expect(preparation.fields.get("scratch"), preparation.line)
    .not.toBe(preparation.fields.get("child_prefix"));
}

test.beforeAll(() => requireBuiltFixtures([
  lifecycleProgramPath,
  threadProgramPath,
  futexProgramPath,
  mappingsProgramPath,
  busyThreadsProgramPath,
  fatalProgramPath,
  externalSignalProgramPath,
  stateProgramPath,
  execChildPath,
]));

test("observes real browser mode 1 quiescence and mode 0 copy dispatch", async ({
  page,
  baseURL,
}) => {
  test.setTimeout(180_000);
  expect(baseURL).toBeTruthy();
  const runtimeErrors = captureRuntimeErrors(page);
  const traces = captureMechanismTraces(page);

  const borrowedTraceStart = traces.length;
  const borrowed = await runBrowserVforkFixture(
    page,
    baseURL!,
    lifecycleProgramPath,
    undefined,
    await initialAddressSpaceBytes(lifecycleProgramPath),
    ["vfork-browser-trace", "no-successful-exec"],
    undefined,
    true,
  );
  const borrowedTraceEnd = traces.length;
  const ordinaryTraceStart = traces.length;
  requireBuiltFixtures([ordinaryForkProgramPath]);
  const ordinary = await runBrowserVforkFixture(
    page,
    baseURL!,
    ordinaryForkProgramPath,
    undefined,
    undefined,
    ["fork-browser-trace"],
    undefined,
    true,
  );
  const ordinaryTraceEnd = traces.length;

  expect(borrowed.exitCode, JSON.stringify(borrowed, null, 2)).toBe(0);
  expect(ordinary.exitCode, JSON.stringify(ordinary, null, 2)).toBe(0);
  expect(ordinary.stdout).toContain("FORK_MEMORY_CLONE_PASS");
  expect(
    runtimeErrors.filter((message) => !/^console: \[\d+\] /.test(message)),
  ).toEqual([]);

  const borrowedDispatches = partitionForkDispatches(browserTraceRun(
    "browser-lifecycle",
    traces,
    borrowedTraceStart,
    borrowedTraceEnd,
  ));
  expect(borrowedDispatches.length).toBeGreaterThan(0);
  for (const dispatch of borrowedDispatches) {
    const sequence = requireCompleteVforkSequence(dispatch);
    expectPrivatePreparationEvidence(sequence.preparation);
  }

  const ordinaryDispatches = partitionForkDispatches(browserTraceRun(
    "browser-ordinary-fork",
    traces,
    ordinaryTraceStart,
    ordinaryTraceEnd,
  ));
  expect(ordinaryDispatches).toHaveLength(1);
  expect(ordinaryDispatches[0].mode).toBe("0");
  const ordinaryPreparations = ordinaryDispatches[0].traces.filter(
    (trace) => trace.event === "fork_prepared",
  );
  expect(ordinaryPreparations).toHaveLength(1);
  expect(ordinaryPreparations[0].fields.get("memory_identity")).toBe("distinct");
  expect(ordinaryPreparations[0].fields.get("live_memory_delta")).toBe("1");
});

test("contains a browser Worker factory failure after the borrow boundary", async ({
  page,
  baseURL,
}) => {
  test.setTimeout(180_000);
  expect(baseURL).toBeTruthy();
  const traces = captureMechanismTraces(page);

  const failureTraceStart = traces.length;
  const result = await runBrowserVforkFixture(
    page,
    baseURL!,
    lifecycleProgramPath,
    undefined,
    await initialAddressSpaceBytes(lifecycleProgramPath),
    ["vfork-browser-start-failure", "no-successful-exec"],
    undefined,
    true,
    true,
  );
  const failureTraceEnd = traces.length;
  const failureDispatches = partitionForkDispatches(browserTraceRun(
    "browser-start-failure",
    traces,
    failureTraceStart,
    failureTraceEnd,
  ));
  expect(failureDispatches).toHaveLength(1);
  const failureSequence = requireVforkStartFailureSequence(
    failureDispatches[0],
  );
  expectPrivatePreparationEvidence(failureSequence.preparation);
  expect(result.exitCode, JSON.stringify(result, null, 2)).toBe(139);
  expect(result.stdout).not.toContain("PARENT_RESUME_ONE");
  expect(result.diagnostics).toHaveLength(1);
  const containment = result.diagnostics.filter((diagnostic) =>
    diagnostic.source === "vfork address-space containment"
  );
  expect(containment).toHaveLength(1);
  expect(containment[0]).toMatchObject({
    status: 139,
    source: "vfork address-space containment",
  });
});

test("vfork replays an actual side module through browser mode 1", async ({
  page,
  baseURL,
}) => {
  test.setTimeout(180_000);
  expect(baseURL).toBeTruthy();
  const runtimeErrors = captureRuntimeErrors(page);
  const traces = captureMechanismTraces(page);
  const fixture = buildVforkSideModuleFixture();

  try {
    const sideTraceStart = traces.length;
    const result = await runBrowserVforkFixture(
      page,
      baseURL!,
      fixture.programPath,
      undefined,
      await initialAddressSpaceBytes(fixture.programPath),
      ["vfork-side-main", "/lib/libvfork-side.so"],
      fixture.libraryPath,
      true,
    );
    const sideTraceEnd = traces.length;

    expect(result.exitCode, JSON.stringify(result, null, 2)).toBe(0);
    expect(result.stderr).toBe("");
    expect(result.diagnostics).toEqual([]);
    expect(
      runtimeErrors.filter((message) => !/^console: \[\d+\] /.test(message)),
    ).toEqual([]);
    expect(result.stdout.match(/PRODUCTION_SIDE_VFORK_ROUND_TRIP/g))
      .toHaveLength(2);
    expect(result.stdout).toContain("PRODUCTION_SIDE_VFORK_PASS");
    const sideDispatches = partitionForkDispatches(browserTraceRun(
      "browser-side-module",
      traces,
      sideTraceStart,
      sideTraceEnd,
    ));
    expect(sideDispatches).toHaveLength(2);
    for (const dispatch of sideDispatches) {
      const sequence = requireCompleteVforkSequence(dispatch);
      expectPrivatePreparationEvidence(sequence.preparation);
    }
  } finally {
    fixture.cleanup();
  }
});

test("vfork keeps its browser parent parked through exit and exec", async ({
  page,
  baseURL,
}) => {
  test.setTimeout(180_000);
  expect(baseURL).toBeTruthy();
  const runtimeErrors = captureRuntimeErrors(page);

  const result = await runBrowserVforkFixture(
    page,
    baseURL!,
    lifecycleProgramPath,
    execChildPath,
  );

  expect(result.exitCode, JSON.stringify(result, null, 2)).toBe(0);
  expect(result.stderr).toBe("");
  expect(result.diagnostics).toEqual([]);
  expect(runtimeErrors).toEqual([]);
  expectOrdered(result.stdout, [
    "CHILD_EXIT_ONE",
    "PARENT_RESUME_ONE",
    "CHILD_EXIT_TWO",
    "PARENT_RESUME_TWO",
    "CHILD_FAILED_EXEC",
    "PARENT_AFTER_FAILED_EXEC_EXIT",
    "GRANDCHILD_OF_VFORK_CHILD",
    "CHILD_REAPED_GRANDCHILD",
    "CHILD_NESTED_VFORK_EAGAIN",
    "CHILD_PTHREAD_EAGAIN",
    "PARENT_AFTER_NESTED_OWNERSHIP",
    "PARENT_AFTER_EXEC_COMMIT",
    "PARENT_REAPED_EXEC_CHILD",
    "argv[1]=from-detached",
    "PARENT_SAW_DETACHED_GRANDCHILD_EXIT",
    "PASS: VFORK_LIFECYCLE",
  ]);
  expect(result.processEvents).toContain("exec");
});

test("vfork repeats on the browser main thread without a second full Memory", async ({
  page,
  baseURL,
}) => {
  test.setTimeout(180_000);
  expect(baseURL).toBeTruthy();
  const runtimeErrors = captureRuntimeErrors(page);

  const result = await runBrowserVforkFixture(
    page,
    baseURL!,
    lifecycleProgramPath,
    undefined,
    await initialAddressSpaceBytes(lifecycleProgramPath),
    ["vfork-browser-fixture", "no-successful-exec"],
  );

  expect(result.exitCode, JSON.stringify(result, null, 2)).toBe(0);
  expect(result.stderr).toBe("");
  expect(result.diagnostics).toEqual([]);
  expect(runtimeErrors).toEqual([]);
  expectOrdered(result.stdout, [
    "CHILD_EXIT_ONE",
    "PARENT_RESUME_ONE",
    "CHILD_EXIT_TWO",
    "PARENT_RESUME_TWO",
    "CHILD_FAILED_EXEC",
    "PARENT_AFTER_FAILED_EXEC_EXIT",
    "CHILD_NESTED_VFORK_EAGAIN",
    "CHILD_PTHREAD_EAGAIN",
    "PARENT_AFTER_NESTED_OWNERSHIP",
    "PARENT_SKIPPED_EXEC_UNDER_NO_COPY_CEILING",
    "PASS: VFORK_LIFECYCLE",
  ]);
});

test("vfork parks only its calling browser pthread", async ({
  page,
  baseURL,
}) => {
  test.setTimeout(180_000);
  expect(baseURL).toBeTruthy();
  const runtimeErrors = captureRuntimeErrors(page);

  const result = await runBrowserVforkFixture(
    page,
    baseURL!,
    threadProgramPath,
    undefined,
    // WHY: pthread creation grows this one admitted address space before
    // vfork. Any full child allocation would then fail the sampled budget;
    // passing proves the browser host retained the existing Memory instead.
    await initialAddressSpaceBytes(threadProgramPath),
  );

  expect(result.exitCode, JSON.stringify(result, null, 2)).toBe(0);
  expect(result.stderr).toBe("");
  expect(result.diagnostics).toEqual([]);
  expect(runtimeErrors).toEqual([]);
  // Only causal order is asserted. The main thread prints
  // MAIN_RELEASED_CHILD after the write that releases the child, so the
  // child's exit and the caller's resume can race that print; both
  // necessarily follow MAIN_SIBLING_RAN and precede MAIN_JOINED_CALLER.
  expectOrdered(result.stdout, [
    "THREAD_BEFORE_VFORK",
    "MAIN_SIBLING_RAN",
    "MAIN_RELEASED_CHILD",
    "MAIN_JOINED_CALLER",
    "MAIN_REAPED_CHILD",
    "PASS: VFORK_FROM_THREAD",
  ]);
  expectOrdered(result.stdout, [
    "THREAD_BEFORE_VFORK",
    "MAIN_SIBLING_RAN",
    "CHILD_THREAD_EXIT",
    "THREAD_CALLER_RESUMED",
    "MAIN_JOINED_CALLER",
    "MAIN_REAPED_CHILD",
    "PASS: VFORK_FROM_THREAD",
  ]);
});

test("a vfork child and its parent's other threads wake each other", async ({ page, baseURL }) => {
  const result = await runBrowserVforkFixture(page, baseURL!, futexProgramPath);
  expect(result).toMatchObject({ exitCode: 0, stdout: "PASS\n", stderr: "", diagnostics: [] });
});

test("a vfork child and its parent's threads get different places in their one browser memory", async ({ page, baseURL }) => {
  const result = await runBrowserVforkFixture(page, baseURL!, mappingsProgramPath);
  expect(result).toMatchObject({ exitCode: 0, stdout: "PASS\n", stderr: "", diagnostics: [] });
});

test("a vfork child keeps the browser memory when a thread of the parent runs another program", async ({ page, baseURL }) => {
  const result = await runBrowserVforkFixture(
    page, baseURL!, mappingsProgramPath, mappingsProgramPath, undefined, ["vfork-mappings", "/bin/vfork-exec-child"],
  );
  expect(result).toMatchObject({ exitCode: 0, stdout: "PASS\n", stderr: "", diagnostics: [] });
});

test("a child of fork and one of vfork can use libc whatever their parent's other threads did", async ({ page, baseURL }) => {
  test.setTimeout(180_000);
  const result = await runBrowserVforkFixture(page, baseURL!, busyThreadsProgramPath);
  expect(result).toMatchObject({ exitCode: 0, stdout: "PASS\n", stderr: "", diagnostics: [] });
});

test("vfork releases its browser parent after trap and signal", async ({
  page,
  baseURL,
}) => {
  test.setTimeout(180_000);
  expect(baseURL).toBeTruthy();
  const runtimeErrors = captureRuntimeErrors(page);

  const result = await runBrowserVforkFixture(
    page,
    baseURL!,
    fatalProgramPath,
    undefined,
    await initialAddressSpaceBytes(fatalProgramPath),
  );

  expect(result.exitCode, JSON.stringify(result, null, 2)).toBe(0);
  expect(result.stderr).toBe("");
  // The intentional child trap is surfaced through both the structured host
  // diagnostic and the browser console. Require that one known failure while
  // rejecting any extra page, request, or lifecycle error.
  expect(runtimeErrors).toHaveLength(1);
  expect(runtimeErrors[0]).toMatch(
    /console: \[process-worker\] Process \d+ failed:.*unreachable/is,
  );
  expectOrdered(result.stdout, [
    "CHILD_BEFORE_TRAP",
    "PARENT_AFTER_TRAP",
    "PARENT_REAPED_TRAP",
    "CHILD_BEFORE_SIGKILL",
    "PARENT_AFTER_SIGKILL",
    "PARENT_REAPED_SIGKILL",
    "PASS: VFORK_FATAL_LIFECYCLE",
  ]);
  expect(result.diagnostics).toHaveLength(1);
  expect(result.diagnostics[0]).toMatchObject({
    status: 132,
    source: "process worker failure",
  });
  expect(result.diagnostics[0].message).toMatch(/unreachable/i);
});

test("a computing vfork child that is killed never shares memory with a parent that runs", async ({
  page,
  baseURL,
  browserName,
}) => {
  test.setTimeout(180_000);
  expect(baseURL).toBeTruthy();
  const runtimeErrors = captureRuntimeErrors(page);

  const result = await runBrowserVforkFixture(
    page,
    baseURL!,
    externalSignalProgramPath,
    undefined,
    await initialAddressSpaceBytes(externalSignalProgramPath),
  );

  expect(result.stderr).toBe("");
  expectOrdered(result.stdout, [
    "VFORK_EXTERNAL_SIGNAL_BEGIN",
    "KILLER_THREAD_READY",
    "CHILD_COMPUTE_LOOP",
    "KILLER_SENT_SIGKILL",
  ]);
  if (browserName === "webkit") {
    // Programs carry retirement checks there (crates/retirement-checks): the
    // child leaves its loop and says so, and that is the proof the parent
    // needs.
    expectOrdered(result.stdout, ["PARENT_RESUMED", "CHILD_HAS_STOPPED"]);
    expect(result.exitCode, JSON.stringify(result, null, 2)).toBe(0);
    expect(result.diagnostics).toEqual([]);
    expect(runtimeErrors).toEqual([]);
    return;
  }
  // Elsewhere the loop goes on until the engine has ended the Worker, which
  // it never reports. So the parent must not run again.
  expect(result.exitCode, JSON.stringify(result, null, 2)).toBe(139);
  expect(result.stdout).not.toContain("PARENT_RESUMED");
  expect(result.diagnostics).toHaveLength(1);
  expect(result.diagnostics[0]).toMatchObject({
    status: 139,
    source: "vfork address-space containment",
  });
  expect(result.diagnostics[0].message).toMatch(/ambiguous child teardown/);
  expect(runtimeErrors).toHaveLength(1);
  expect(runtimeErrors[0]).toMatch(
    /console: \[vfork\] containing shared address space after ambiguous child teardown/,
  );
});

test("vfork preserves browser-visible POSIX process state", async ({
  page,
  baseURL,
}) => {
  test.setTimeout(180_000);
  expect(baseURL).toBeTruthy();
  const runtimeErrors = captureRuntimeErrors(page);

  const result = await runBrowserVforkFixture(
    page,
    baseURL!,
    stateProgramPath,
    undefined,
    await initialAddressSpaceBytes(stateProgramPath),
  );

  expect(result.exitCode, JSON.stringify(result, null, 2)).toBe(0);
  expect(result.stderr).toBe("");
  expect(result.diagnostics).toEqual([]);
  expect(runtimeErrors).toEqual([]);
  expectOrdered(result.stdout, [
    "CHILD_INHERITED_POSIX_STATE",
    "CHILD_MUTATED_PRIVATE_POSIX_STATE",
    "CHILD_CONFIRMED_PRIVATE_POSIX_MUTATIONS",
    "PARENT_AFTER_STATE_CHILD",
    "PARENT_POSIX_STATE_UNCHANGED",
    "PARENT_REAPED_STATE_CHILD",
    "PARENT_CONFIRMED_EXACT_REAP",
    "PASS: VFORK_POSIX_STATE",
  ]);
});
