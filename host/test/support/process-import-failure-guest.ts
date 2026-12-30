import type { ForkActivationRegistry } from "../../src/program/fork-activation-registry";
import {
  buildForkExceptionImports,
  FORK_EXCEPTION_BROKER_THROW_RECIPE_IMPORT,
  ForkExceptionBroker,
} from "../../src/program/fork-exception-provider";
import type { ForkCore } from "../../src/program/fork-core";
import { routeImportObject } from "../../src/program/process-imports";
import { CH_RETURN, CH_SIG_SIGNUM, CH_SIG_SI_CODE, CH_SYSCALL } from "../../src/generated/abi";
import { ProcessImportFailures } from "../../src/program/process-import-failure";
import { centralizedWorkerMain } from "../../src/program/main";
import type { WorkerFailure } from "../../src/program/worker-failure";
import { EXIT_RETIRE_SIGNAL_CODE, type WorkerToHostMessage } from "../../src/program/worker-protocol";
import { plainProgramFacts } from "./program-facts";

// WHY an empty module: these hand-built guests import no
// kandelo.syscall-submit version, so the Worker never instantiates the submit
// module, and this fixture also runs in browsers, where the kernel's real
// module (host/test/support/syscall-submit-module.ts) cannot be booted from
// Node files. The guest is not an on-demand fork program either, so the
// Worker never instantiates the fork resume generator. The modules have no
// exports, so any use of them would fail loudly.
const UNUSED_MODULE = new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));
const UNUSED_SYSCALL_SUBMIT = { memory32: UNUSED_MODULE, memory64: UNUSED_MODULE };

function nameBytes(value: string): number[] {
  const bytes = new TextEncoder().encode(value);
  return [bytes.length, ...bytes];
}

// Build the same small EH guest in both engines without provisioning an SDK.
function guestBytes(
  module: string,
  name: string,
  args: readonly number[],
  options: { returnsCatchResult?: boolean } = {},
): ArrayBuffer {
  // Inputs and section lengths all fit under the single-byte LEB limits.
  const i32 = 0x7f;
  const result = !options.returnsCatchResult;
  const types = [2, 0x60, args.length, ...args.map(() => i32),
    ...(result ? [1, i32] : [0]),
    0x60, 0, ...(options.returnsCatchResult ? [1, i32] : [0])];
  const imports = [1, ...nameBytes(module), ...nameBytes(name), 0, 0];
  const exports = [1, ...nameBytes(options.returnsCatchResult ? "run" : "_start"),
    0, 1];
  const call = [...args.flatMap(arg => [0x41, arg & 0x7f]), 0x10, 0];
  // (block $caught (try_table (catch_all $caught) ... (call $import))
  //   (return [0])) [1]. A returned 1 proves the guest caught the throw.
  const body = [0, 0x02, 0x40, 0x1f, 0x40, 1, 2, 0, ...call, ...(result ? [0x1a] : []),
    0x0b, ...(result ? [] : [0x41, 0]), 0x0f, 0x0b, ...(result ? [] : [0x41, 1]), 0x0b];
  return new Uint8Array([
    0, 97, 115, 109, 1, 0, 0, 0,
    1, types.length, ...types, 2, imports.length, ...imports,
    3, 2, 1, 1, 7, exports.length, ...exports, 10, body.length + 2, 1, body.length, ...body,
  ]).buffer;
}

export async function runWorkerImportGuest(exitMarker = false) {
  const source = guestBytes("env", "__wasm_dlopen_prepare", [-1, 1, 0, 0, 0]);
  const programBytes = new SharedArrayBuffer(source.byteLength);
  new Uint8Array(programBytes).set(new Uint8Array(source));
  const pid = 71;
  const memory = new WebAssembly.Memory({ initial: 4, maximum: 4, shared: true });
  const channelOffset = 2 * 65_536;
  const view = new DataView(memory.buffer);
  const messages: WorkerToHostMessage[] = [];
  const syscalls: number[] = [];
  const wait = Atomics.wait;
  // This fixture owns a synchronous channel peer. The real worker still
  // performs import construction, Wasm execution and terminal reporting.
  Atomics.wait = () => {
    syscalls.push(view.getUint32(channelOffset + CH_SYSCALL, true));
    view.setBigInt64(channelOffset + CH_RETURN, 0n, true);
    return "not-equal";
  };
  let failure: WorkerFailure | undefined;
  try {
    failure = await centralizedWorkerMain({
      postMessage(message: WorkerToHostMessage) {
        messages.push(message);
        if (exitMarker && message.type === "ready") {
          view.setUint32(channelOffset + CH_SIG_SIGNUM, 9, true);
          view.setUint32(channelOffset + CH_SIG_SI_CODE, EXIT_RETIRE_SIGNAL_CODE, true);
        }
      },
    } as unknown as Parameters<typeof centralizedWorkerMain>[0], {
      type: "centralized_init", pid, memory, channelOffset, programBytes, programFacts: plainProgramFacts(new WebAssembly.Module(source)), secureExec: false, syscallSubmit: UNUSED_SYSCALL_SUBMIT, forkResumeStatus: new SharedArrayBuffer(4),
    });
  } finally {
    Atomics.wait = wait;
  }
  return { messages, failure, syscalls };
}

export function runExceptionReplayGuest(recipeId: number) {
  const failures = new ProcessImportFailures(() => false);
  // What an activation throws again is an exception of the program, whatever
  // its class.
  const replayed = new WebAssembly.RuntimeError("deliberate replay");
  const registry = {
    getActivation: () => ({ exceptionProvider: { throwRecipe() { throw replayed; } } }),
    references: { exception: (id: number) => id === 1 ? { module: 0, layout: 0 } : null },
  } as unknown as ForkActivationRegistry;
  const env = buildForkExceptionImports({
    activationId: 0, registry, core: undefined as unknown as ForkCore,
    broker: new ForkExceptionBroker(registry, "test broker"), onFailure: failures.trap,
    provider: () => { throw new Error("this recipe does not use an activation provider"); },
  });
  const bytes = guestBytes("env", FORK_EXCEPTION_BROKER_THROW_RECIPE_IMPORT, [recipeId], { returnsCatchResult: true });
  const imports = routeImportObject([{
    module: "env", name: FORK_EXCEPTION_BROKER_THROW_RECIPE_IMPORT, signature: { params: [0x7f], results: [] },
  }], { env });
  const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes), imports);
  try {
    return { caught: (instance.exports.run as () => number)() === 1 };
  } catch (error) {
    const original = failures.diagnostic?.error;
    return {
      trapped: error instanceof WebAssembly.RuntimeError,
      diagnostic: original instanceof Error ? original.message : String(original),
    };
  }
}
