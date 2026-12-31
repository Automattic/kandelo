import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";

import { resolveBinary } from "../src/shared/binary-resolver";
import { initialAddressSpaceBytes } from "./support/program-layout";
import { runCentralizedProgram } from "./centralized-test-helper";

const lifecycleProgram = resolveBinary("programs/vfork-lifecycle.wasm");
const threadProgram = resolveBinary("programs/vfork-from-thread.wasm");
const fatalProgram = resolveBinary("programs/vfork-fatal-lifecycle.wasm");
const externalSignalProgram = resolveBinary(
  "programs/vfork-external-signal.wasm",
);
const futexProgram = resolveBinary("programs/vfork-futex.wasm");
const mappingsProgram = resolveBinary("programs/vfork-mappings.wasm");
const stateProgram = resolveBinary("programs/vfork-posix-state.wasm");
const execChild = resolveBinary("programs/exec-child.wasm");

function expectOrdered(output: string, markers: readonly string[]): void {
  let previous = -1;
  for (const marker of markers) {
    const index = output.indexOf(marker);
    expect(index, `missing output marker ${marker}`).toBeGreaterThan(previous);
    previous = index;
  }
}

describe("production vfork lifecycle", () => {
  it(
    "keeps the parent parked through exit and failed exec, then releases on exec",
    async () => {
      const events: string[] = [];
      const result = await runCentralizedProgram({
        programPath: lifecycleProgram,
        argv: ["vfork-lifecycle"],
        execPrograms: new Map([
          ["/bin/vfork-exec-child", execChild],
        ]),
        useDefaultRootfs: false,
        timeout: 15_000,
        onProcessEvent: (event) => events.push(event.kind),
      });

      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stderr).toBe("");
      expect(result.hostDiagnostics).toEqual([]);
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
      expect(events).toContain("exec");
    },
  );

  it(
    "repeats main-thread vfork without admitting a second full Memory",
    async () => {
      const result = await runCentralizedProgram({
        programPath: lifecycleProgram,
        argv: ["vfork-lifecycle", "no-successful-exec"],
        useDefaultRootfs: false,
        timeout: 15_000,
        maxProcessMemoryBytes: await initialAddressSpaceBytes(lifecycleProgram),
      });

      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stderr).toBe("");
      expect(result.hostDiagnostics).toEqual([]);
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
    },
  );

  it(
    "parks a pthread caller while its sibling and child use independent channels",
    async () => {
      const result = await runCentralizedProgram({
        programPath: threadProgram,
        argv: ["vfork-from-thread"],
        useDefaultRootfs: false,
        timeout: 15_000,
        // WHY: this budget admits exactly the parent's initial address space.
        // pthread creation grows it before vfork, so any attempted child
        // allocation would sample an already-exhausted budget and fail. A
        // passing child therefore used the parent's existing Memory alias.
        maxProcessMemoryBytes: await initialAddressSpaceBytes(threadProgram),
      });

      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stderr).toBe("");
      expect(result.hostDiagnostics).toEqual([]);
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
    },
  );

  it("lets the child and the parent's other threads wake each other", async () => {
    const result = await runCentralizedProgram({
      programPath: futexProgram, argv: ["vfork-futex"], useDefaultRootfs: false, timeout: 15_000,
    });
    expect(result.stdout).toBe("PASS\n");
    expect(result.exitCode, result.stderr).toBe(0);
  });

  it("gives the child and the parent's other threads different places in their one memory", { timeout: 60_000 }, async () => {
    const result = await runCentralizedProgram({
      programPath: mappingsProgram, argv: ["vfork-mappings"], useDefaultRootfs: false, timeout: 50_000,
    });
    expect(result.stdout, result.stderr).toBe("PASS\n");
    expect(result.exitCode, result.stderr).toBe(0);
  });

  it("leaves the memory to the child when a thread of the parent runs another program", { timeout: 60_000 }, async () => {
    const path = "/bin/vfork-mappings";
    const result = await runCentralizedProgram({
      programPath: mappingsProgram, argv: ["vfork-mappings", path], execPrograms: new Map([[path, mappingsProgram]]),
      useDefaultRootfs: false, timeout: 50_000,
    });
    expect(result.stdout, result.stderr).toBe("PASS\n");
    expect(result.exitCode, result.stderr).toBe(0);
  });

  it(
    "releases the parent after exact trap and signal teardown",
    async () => {
      const result = await runCentralizedProgram({
        programPath: fatalProgram,
        argv: ["vfork-fatal-lifecycle"],
        useDefaultRootfs: false,
        timeout: 15_000,
        maxProcessMemoryBytes: await initialAddressSpaceBytes(fatalProgram),
      });

      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stderr).toBe("");
      expectOrdered(result.stdout, [
        "CHILD_BEFORE_TRAP",
        "PARENT_AFTER_TRAP",
        "PARENT_REAPED_TRAP",
        "CHILD_BEFORE_SIGKILL",
        "PARENT_AFTER_SIGKILL",
        "PARENT_REAPED_SIGKILL",
        "PASS: VFORK_FATAL_LIFECYCLE",
      ]);
      expect(result.hostDiagnostics).toHaveLength(1);
      expect(result.hostDiagnostics[0]).toMatchObject({
        status: 132,
        source: "process worker failure",
      });
      expect(result.hostDiagnostics[0].message).toMatch(/unreachable/i);
    },
  );

  it(
    "goes on after a compute-running borrower was killed, which Node joins",
    async () => {
      const result = await runCentralizedProgram({
        programPath: externalSignalProgram,
        argv: ["vfork-external-signal"],
        useDefaultRootfs: false,
        timeout: 15_000,
        maxProcessMemoryBytes: await initialAddressSpaceBytes(externalSignalProgram),
      });

      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stderr).toBe("");
      // `CHILD_HAS_STOPPED` says that it no longer wrote to their memory.
      expectOrdered(result.stdout, [
        "VFORK_EXTERNAL_SIGNAL_BEGIN",
        "KILLER_THREAD_READY",
        "CHILD_COMPUTE_LOOP",
        "KILLER_SENT_SIGKILL",
        "PARENT_RESUMED",
        "CHILD_HAS_STOPPED",
      ]);
      expect(result.hostDiagnostics).toEqual([]);
    },
    20_000,
  );

  it(
    "preserves independent POSIX state and shared open-file descriptions",
    async () => {
      const result = await runCentralizedProgram({
        programPath: stateProgram,
        argv: ["vfork-posix-state"],
        timeout: 15_000,
        maxProcessMemoryBytes: await initialAddressSpaceBytes(stateProgram),
      });

      expect(result.exitCode, result.stderr).toBe(0);
      expect(result.stderr).toBe("");
      expect(result.hostDiagnostics).toEqual([]);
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
    },
  );
});
