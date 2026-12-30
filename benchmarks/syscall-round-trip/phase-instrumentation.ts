import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { Plugin } from "esbuild";

// Keep measurement-only probes out of the normal program and runtime builds.
function insert(source: string, anchor: string, replacement: string): string {
  const first = source.indexOf(anchor);
  if (first < 0 || source.indexOf(anchor, first + anchor.length) >= 0) {
    throw Error(`Phase instrumentation anchor changed: ${anchor}`);
  }
  return source.replace(anchor, () => replacement);
}

export function phaseGlue(glueDir: string, count: number, compile: () => void) {
  const stage = mkdtempSync(join(tmpdir(), "syscall-phase-glue-"));
  const previous = process.env.WASM_POSIX_GLUE_DIR;
  try {
    cpSync(glueDir, stage, { recursive: true });
    const file = join(stage, "channel_syscall.c");
    let source = readFileSync(file, "utf8");
    const mark = (index: number) => `if (n == SYS_getpid && phase_enabled)
        phase_samples[phase_index][${index}] = kernel_heap_safepoint() >> 1;`;
    const section = source.indexOf("restart_wait_syscall:");
    const header = source.slice(0, section);
    source = source.slice(section);
    for (const [index, anchor] of [
      [0, "    base = get_channel_base();"],
      [1, "        __c11_atomic_store((_Atomic int32_t *)(uintptr_t)(addr + CH_STATUS),"],
      [2, "    /* Block until the kernel sets status"],
      [3, "    /* Read result — re-read base from global for safety */"],
    ] as const) {
      // Only the first matching assignment following the retry label belongs
      // to request preparation.
      const position = source.indexOf(anchor);
      if (position < 0) throw Error(`Missing guest phase ${index}`);
      source = source.slice(0, position) + mark(index) + "\n" + source.slice(position);
    }
    source = insert(source, "bound = kernel_heap_safepoint();",
      "bound = (kernel_heap_safepoint() & 1) ? HEAP_SAFEPOINT_FIRST_BOUND_NS : -1;");
    source = insert(source, "    /* Return in musl's expected format:", `    ${mark(4)}
    if (n == SYS_getpid && phase_enabled) phase_index++;
    /* Return in musl's expected format:`);
    const declarations = `
int phase_enabled;
int phase_index;
int64_t phase_samples[${count}][5];
`;
    const declarationPoint = header.indexOf("static int64_t heap_safepoint_bound_ns");
    writeFileSync(file, header.slice(0, declarationPoint) + declarations + header.slice(declarationPoint) + source);
    process.env.WASM_POSIX_GLUE_DIR = stage;
    return compile();
  } finally {
    if (previous === undefined) delete process.env.WASM_POSIX_GLUE_DIR;
    else process.env.WASM_POSIX_GLUE_DIR = previous;
    rmSync(stage, { recursive: true, force: true });
  }
}

export function instrumentRuntime({
  phases, splitCapture = false, splitExecution = false,
}: { phases: boolean; splitCapture?: boolean; splitExecution?: boolean }): Plugin {
  const prelude = `const phaseClock = () => performance.timeOrigin + performance.now();`;
  return {
    name: "syscall-phase-instrumentation",
    setup(build) {
      build.onLoad({ filter: /\/(?:kernel\/driver|heap-safepoint|group-memory-resources)\.ts$/ }, ({path}) => {
        const kernelWorker = path.endsWith("/kernel/driver.ts");
        if (!phases && !kernelWorker) return;
        let source = readFileSync(path, "utf8");
        if (splitCapture && kernelWorker) {
          // Run both transport variants against identical kernel and SDK bytes.
          source = insert(source, "protocol.commands.captureExecute : protocol.commands.captureDispatch",
            "protocol.commands.capture : protocol.commands.capture");
        }
        if (splitExecution && kernelWorker) {
          source = insert(source, "protocol.commands.captureExecute", "protocol.commands.captureDispatch");
        }
        if (!phases) return { contents: source, loader: "ts" };
        if (path.endsWith("/heap-safepoint.ts")) {
          source = insert(source, "    return bound;", `    return (BigInt(Math.round(phaseClock() * 1000)) << 1n) | BigInt(bound > 0n);`);
        } else if (path.endsWith("/group-memory-resources.ts")) {
          source = insert(source, "    return Atomics.notify(this.#wordResource(id, address).words, address / 4, count);",
            `    const words = this.#wordResource(id, address).words;
    const row = (globalThis as any).phaseDispatch;
    const record = row?.end && !row.notify;
    if (record) row.notify = phaseClock();
    const awakened = Atomics.notify(words, address / 4, count);
    if (record) row.notifyEnd = phaseClock();
    return awakened;`);
        } else {
          source = insert(source, "    if (currentStatus === CH_PENDING) {", `    if (currentStatus === CH_PENDING) {
      (globalThis as any).phaseReady = { time: phaseClock(), inRelistenTask };`);
          source = insert(source, "    if (!this.#captureChannelRequest(channel, entry)) return;", `    const start = phaseClock();
    (globalThis as any).phaseDispatch = undefined;
    if (!this.#captureChannelRequest(channel, entry)) return;
    if (this.activeChannelRequests.get(channel)?.syscallNr === ABI_SYSCALLS.Getpid) {
      const executed = this.activeChannelRequests.get(channel)?.executed;
      const executedAt = executed === undefined ? undefined : phaseClock();
      const row = { start, ready: (globalThis as any).phaseReady, handler: executedAt, end: executedAt };
      ((globalThis as any).phaseRows ??= []).push(row);
      (globalThis as any).phaseDispatch = row;
    }`);
          source = insert(source, `      stage(lease);
      const previousHandlePid = this.currentHandlePid;`, `      stage(lease);
      const row = (globalThis as any).phaseDispatch;
      if (row) row.handler = phaseClock();
      const previousHandlePid = this.currentHandlePid;`);
          source = insert(source, `        this.currentHandlePid = previousHandlePid;
      }
      return finish(lease);`, `        this.currentHandlePid = previousHandlePid;
        if (row) row.end = phaseClock();
      }
      return finish(lease);`);
          const notify = `    kernelEntryIntrinsicApply(
      kernelEntryIntrinsicAtomicsNotify,
      kernelEntryIntrinsicAtomics,
      [i32View, statusIndex, 1],
    );`;
          source = insert(source, notify, `    const phase = (globalThis as any).phaseDispatch;
    if (phase?.end) phase.notify = phaseClock();
${notify}
    if (phase?.end) phase.notifyEnd = phaseClock();`);
        }
        return { contents: prelude + "\n" + source, loader: "ts" };
      });
    },
  };
}
