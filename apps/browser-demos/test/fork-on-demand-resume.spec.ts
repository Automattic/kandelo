/**
 * On-demand fork resume in the browser host: the fixtures and cases of
 * host/test/fork-on-demand-resume.test.ts, run in both instrumentation
 * modes. Replay is the baseline, so a case that fails there is a fixture
 * problem, not an on-demand one. Also the side-module cases of
 * host/test/fork-on-demand-side-module.test.ts, and the guest-local
 * continuation cases of host/test/local-continuation.test.ts.
 */
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import type { Page } from "@playwright/test";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import {
  FORK_ON_DEMAND_ARGS,
  FORK_SIDE_CASES,
  FORK_SIDE_LIBRARY_PATH,
  buildForkSideFixture,
} from "../../../host/test/support/fork-side-module-fixtures";
import {
  CONTINUATION_CASES,
  FROZEN_CONTINUATION_PROGRAMS,
  buildContinuationProgram,
  frozenContinuationProgram,
} from "../../../host/test/support/local-continuation-fixtures";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

const ON_DEMAND = FORK_ON_DEMAND_ARGS;
const BUILD_TIMEOUT_MS = 120_000;

interface Case {
  readonly name: string;
  readonly source: URL;
  readonly contains: readonly string[];
  readonly maxProcessMemoryBytes?: number;
  readonly maxProgramMemoryBytes?: number;
  /**
   * Why the case is expected to fail on this engine and mode: a documented
   * platform boundary, not a defect of the case.
   */
  readonly knownFailure?: (browserName: string, mode: string) => string | undefined;
}

const program = (name: string) => new URL(`../../../programs/${name}`, import.meta.url);

const cases: readonly Case[] = [
  {
    name: "P-01 child and parent resume",
    source: program("p_01_fork_main_thread.c"),
    contains: ["PRE_FORK", "CHILD: pid=", "PARENT: child=", "PASS: P-01"],
  },
  {
    name: "P-03 child inherits a locked mutex",
    source: program("p_03_fork_holding_mutex.c"),
    contains: ["LOCKED", "PRE_FORK", "CHILD: trylock=EBUSY", "CHILD: unlocked", "PASS: P-03"],
  },
  {
    name: "P-07 a resumed child forks again from generated code",
    source: program("p_07_recursive_fork.c"),
    contains: ["PARENT: pre-fork-1", "CHILD: pre-fork-2", "GRANDCHILD: ok", "CHILD: child=", "PARENT: child=", "PASS: P-07"],
  },
  {
    name: "P-10 a deep linked continuation",
    source: program("p_10_deep_linked_continuation.c"),
    contains: ["PRE_DEEP_FORK", "DEEP_CHILD: ok", "DEEP_PARENT: child=", "PASS: P-10"],
    // 4,096 frames exceed the engine stack (docs/browser-support.md#engine-stack-depth):
    // WebKit's in either mode, and Chromium's when resumed through generated
    // continuations, whose V8 frames are larger. Measured edges are in
    // docs/plans/2026-12-18-on-demand-fork-resume-design.md (Risks).
    knownFailure: (browserName) =>
      browserName === "webkit"
        ? "WebKit's engine stack is shallower than 4,096 frames in both modes"
        : undefined,
  },
  {
    name: "frames of a large function resume in code of their own",
    source: new URL("../../../host/test/fixtures/fork-large-frames.c", import.meta.url),
    contains: ["GRANDCHILD: ok", "CHILD: ok", "PARENT: ok"],
  },
  {
    name: "P-06 fork from a pthread",
    source: program("p_06_fork_from_thread.c"),
    contains: ["THREAD_STARTED", "PRE_FORK_THREAD", "CHILD_THREAD: ok", "PARENT_THREAD: child=", "PASS: P-06"],
  },
  {
    name: "K-03 fork from a pthread cleanup handler",
    source: program("k_03_fork_in_pthread_cleanup.c"),
    contains: ["THREAD_STARTED", "IN_CLEANUP arg=42", "PRE_FORK", "CHILD: ok", "PASS: K-03"],
  },
  {
    name: "a child forked from a pthread returns from its start routine",
    source: new URL("../../../host/test/fixtures/fork-thread-return.c", import.meta.url),
    contains: ["CHILD_THREAD: saved=42", "PARENT_THREAD: saved=42", "PASS"],
  },
  {
    name: "P-08 vfork",
    source: program("p_08_vfork.c"),
    contains: ["PRE_VFORK", "PARENT: child=", "PASS: P-08"],
  },
  {
    name: "a vfork child resumes from the parent's frames, and so does the parent",
    source: new URL("../../../host/test/fixtures/fork-vfork-deep.c", import.meta.url),
    contains: ["PRE_VFORK", "PARENT: sum=110", "PASS"],
  },
  {
    name: "a fork the kernel refuses resumes the parent with errno",
    source: new URL("../../../host/test/fixtures/fork-refused-resume.c", import.meta.url),
    contains: ["REFUSED: ", "saved=42", "RECOVERED", "PASS"],
    // A few of the fixture's 64 MiB copies fill it.
    maxProcessMemoryBytes: 400 * 1024 * 1024,
  },
  {
    name: "P-11 frame storage that runs out returns ENOMEM and keeps the parent",
    source: program("p_11_fork_continuation_enomem.c"),
    contains: [
      "ROOT_CONTINUATION_ENOMEM: ok",
      "ROOT_NO_PHANTOM_CHILD: ok",
      "ROOT_PARENT_USABLE: ok",
      "CONTINUATION_ENOMEM: ok",
      "NO_PHANTOM_CHILD: ok",
      "CONTINUATION_PAGE_REUSED: ok",
      "RECOVERY_CHILD: ok",
      "RECOVERY_PARENT: child=",
      "PASS: P-11",
    ],
    // The fixture fills its address space; keep that small.
    maxProgramMemoryBytes: 24 * 1024 * 1024,
    // It forks 4,096 frames deep, like P-10, which WebKit's engine stack
    // does not reach in either mode (docs/browser-support.md#engine-stack-depth).
    knownFailure: (browserName) =>
      browserName === "webkit"
        ? "WebKit's engine stack is shallower than 4,096 frames in both modes"
        : undefined,
  },
  {
    name: "fork sinks resume in place, and a sink-rooted child forks again",
    source: new URL("../../../host/test/fixtures/fork-sink.c", import.meta.url),
    contains: ["PRE_FORK", "SINK 1: 111", "SINK 2: 130", "SINK 3: 119", "VFORK_SINK: 158", "PASS"],
  },
];

const modes = [
  { mode: "replay", args: ["--resume", "replay"] },
  { mode: "on-demand", args: ON_DEMAND },
] as const;

interface BrowserRun {
  readonly status: number;
  readonly stdout: string;
  readonly stderr: string;
  readonly diagnostics: unknown[];
}

/**
 * Boot a browser kernel on an image holding `files` and run /bin/probe
 * with `argv`.
 */
async function runInBrowser(
  page: Page,
  baseURL: string | undefined,
  files: readonly { readonly path: string; readonly host: string }[],
  argv: readonly string[],
  limits: { readonly maxProcessMemoryBytes?: number; readonly maxProgramMemoryBytes?: number } = {},
): Promise<BrowserRun> {
  const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
  const image = KandeloImageFs.create();
  const directories = new Set<string>();
  for (const { path, host } of files) {
    // Each file sits one level below the root, as /bin/probe does.
    const directory = path.slice(0, path.lastIndexOf("/"));
    if (!directories.has(directory)) image.mkdir(directory, 0o755);
    directories.add(directory);
    image.writeFile(path, readFileSync(host), 0o755);
  }
  const imageBytes = await image.saveImage();
  await page.route("**/__fork_kernel", (route) => route.fulfill({ body: kernelBytes }));
  await page.route("**/__fork_image", (route) => route.fulfill({ body: Buffer.from(imageBytes) }));
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
  const result = await page.evaluate(async ({ url, argv, maxProcessMemoryBytes, maxProgramMemoryBytes }) => {
    const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
    const state = { stdout: "", stderr: "", diagnostics: [] as unknown[] };
    const kernel = new BrowserComputer({
      ...(maxProgramMemoryBytes === undefined ? {} : { maxProgramMemoryBytes }),
      onStdout: (_pid: number, data: Uint8Array) => { state.stdout += new TextDecoder().decode(data); },
      onStderr: (_pid: number, data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
      onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
    }, {
      ...(maxProcessMemoryBytes === undefined ? {} : { maxProcessMemoryBytes }),
    });
    await kernel.start({
      from: new Uint8Array(await (await fetch("/__fork_image")).arrayBuffer()),
      kernel: await (await fetch("/__fork_kernel")).arrayBuffer(),
    });
    const child = await kernel.spawn("/bin/probe", argv, { uid: 1000, gid: 1000 });
    const status = await child.exit;
    await internals(kernel).terminateProcess(child.pid, 0);
    return { ...state, status };
  }, { url: new URL(`/@fs${module}`, baseURL).href, argv: [...argv], ...limits });
  expect(errors).toEqual([]);
  return result;
}

function describeRun(result: BrowserRun): string {
  return `stdout:\n${result.stdout}\nstderr:\n${result.stderr}\n`
    + `diagnostics:\n${JSON.stringify(result.diagnostics, null, 2)}`;
}

// A wasm64 program carries 64-bit pointers through the frame accessors, the
// node links and the generated cursors; these cases cover each of those.
const wasm64Cases = cases.filter(({ name }) =>
  /^(P-01|P-07|P-06|P-08) /.test(name) || name.startsWith("fork sinks"));
const archCases = [
  { arch: "wasm32", cases },
  { arch: "wasm64", cases: wasm64Cases },
] as const;

for (const { mode, args } of modes) {
  test.describe(`${mode} fork resume`, () => {
    test.use({ serviceWorkers: "block" });
    for (const { arch, cases } of archCases) for (const {
      name, source, contains, maxProcessMemoryBytes, maxProgramMemoryBytes, knownFailure,
    } of cases) {
      test(arch === "wasm32" ? name : `${name} (wasm64)`, async ({ page, baseURL, browserName }) => {
        const reason = knownFailure?.(browserName, mode);
        test.fail(reason !== undefined, reason);
        test.setTimeout(BUILD_TIMEOUT_MS + 60_000);
        const fixture = compileSdkFixture(source, [], {
          forkInstrument: true,
          forkInstrumentArgs: [...args],
          arch,
          timeout: BUILD_TIMEOUT_MS,
        });
        try {
          const result = await runInBrowser(
            page,
            baseURL,
            [{ path: "/bin/probe", host: fixture.programPath }],
            ["probe"],
            { maxProcessMemoryBytes, maxProgramMemoryBytes },
          );
          expect(result.status, describeRun(result)).toBe(0);
          for (const fragment of contains) expect(result.stdout).toContain(fragment);
        } finally {
          fixture.cleanup();
        }
      });
    }
    for (const { name, library, main, contains } of FORK_SIDE_CASES) {
      test(`side module: ${name}`, async ({ page, baseURL }) => {
        test.setTimeout(BUILD_TIMEOUT_MS + 60_000);
        const fixture = buildForkSideFixture(library, main, args);
        try {
          const result = await runInBrowser(
            page,
            baseURL,
            [
              { path: "/bin/probe", host: fixture.programPath },
              { path: FORK_SIDE_LIBRARY_PATH, host: fixture.libraryPath },
            ],
            ["probe", FORK_SIDE_LIBRARY_PATH],
          );
          expect(result.status, describeRun(result)).toBe(0);
          for (const fragment of contains) expect(result.stdout).toContain(fragment);
        } finally {
          fixture.cleanup();
        }
      });
    }
    for (const { name, source, cflags, refusesReplay, stdout } of CONTINUATION_CASES) {
      if (mode === "replay" && refusesReplay) continue;
      test(`continuation: ${name}`, async ({ page, baseURL }) => {
        test.setTimeout(BUILD_TIMEOUT_MS + 60_000);
        const fixture = buildContinuationProgram(source, args, cflags);
        try {
          const result = await runInBrowser(
            page,
            baseURL,
            [{ path: "/bin/probe", host: fixture.programPath }],
            ["probe"],
          );
          expect(result.status, describeRun(result)).toBe(0);
          expect(result.stdout).toBe(stdout);
        } finally {
          fixture.cleanup();
        }
      });
    }
  });
}

for (const frozen of FROZEN_CONTINUATION_PROGRAMS) {
  test(`continuation: a ${frozen.name} program built earlier`, async ({ page, baseURL }) => {
    const result = await runInBrowser(
      page,
      baseURL,
      [{ path: "/bin/probe", host: frozenContinuationProgram(frozen) }],
      ["probe"],
    );
    expect(result.status, describeRun(result)).toBe(0);
    expect(result.stdout).toBe(frozen.stdout);
  });
}
