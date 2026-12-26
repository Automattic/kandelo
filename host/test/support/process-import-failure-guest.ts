import { readWasmFunctionImports } from "../../src/constants";
import { ForkActivationRegistry } from "../../src/fork-activation-registry";
import {
  buildForkExceptionImports,
  FORK_EXCEPTION_BROKER_THROW_RECIPE_IMPORT,
  ForkExceptionBroker,
} from "../../src/fork-exception-provider";
import { createForkExternrefImportMailbox } from "../../src/fork-externref-import-mailbox";
import { ForkHostImportWorkerRuntime } from "../../src/fork-host-import-runtime";
import { ForkExternrefTokenCache, ForkExternrefTokenRecipeProvider } from "../../src/fork-reference-broker";
import { FORK_HOST_EXCEPTION_ACTIVATION_ID } from "../../src/fork-reference-transaction";
import { ABI_SYSCALLS, CH_ARGS, CH_RETURN, CH_SIG_SIGNUM, CH_SIG_SI_CODE, CH_SYSCALL } from "../../src/generated/abi";
import { ProcessImportFailures } from "../../src/process-import-failure";
import { centralizedWorkerMain } from "../../src/worker-main";
import { EXIT_RETIRE_SIGNAL_CODE, type WorkerToHostMessage } from "../../src/worker-protocol";

const WASI = "wasi_snapshot_preview1";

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
  options: { wasi?: boolean; result?: boolean; returnsCatchResult?: boolean; exit?: boolean } = {},
): ArrayBuffer {
  // Inputs and section lengths all fit under the single-byte LEB limits.
  const i32 = 0x7f;
  const types = [2, 0x60, args.length, ...args.map(() => i32),
    ...(options.result ? [1, i32] : [0]),
    0x60, 0, ...(options.returnsCatchResult ? [1, i32] : [0])];
  const imports = [options.wasi ? 2 : 1, ...nameBytes(module), ...nameBytes(name), 0, 0];
  if (options.wasi) {
    imports.push(...nameBytes(WASI), ...nameBytes("proc_exit"), 0, 0);
  }
  const exports = [1, ...nameBytes(options.returnsCatchResult ? "run" : "_start"),
    0, options.wasi ? 2 : 1];
  const call = [...args.flatMap(arg => [0x41, arg & 0x7f]), 0x10, 0];
  // (block $caught (try_table (catch_all $caught) ... (call $import))
  //   (return [0])) [1]. A returned 1 proves the guest caught the throw.
  const body = options.exit
    ? [0, ...call, 0x00, 0x0b]
    : [0, 0x02, 0x40, 0x1f, 0x40, 1, 2, 0, ...call, ...(options.result ? [0x1a] : []),
       0x0b, ...(options.returnsCatchResult ? [0x41, 0] : []), 0x0f, 0x0b,
       ...(options.returnsCatchResult ? [0x41, 1] : []), 0x0b];
  return new Uint8Array([
    0, 97, 115, 109, 1, 0, 0, 0,
    1, types.length, ...types, 2, imports.length, ...imports,
    3, 2, 1, 1, 7, exports.length, ...exports, 10, body.length + 2, 1, body.length, ...body,
  ]).buffer;
}

export type WorkerGuest = "loader-range" | "wasi-stub" | "wasi-range" | "wasi-exit";

export async function runWorkerImportGuest(mode: WorkerGuest, exitMarker = false) {
  const source = {
    "loader-range": () => guestBytes("env", "__wasm_dlopen_prepare", [-1, 1, 0, 0, 0], { result: true }),
    "wasi-stub": () => guestBytes("env", "missing_wasi_service", [0], { wasi: true }),
    "wasi-range": () => guestBytes(WASI, "fd_read", [0, 0, 0, 0], { result: true }),
    "wasi-exit": () => guestBytes(WASI, "proc_exit", [23], { exit: true }),
  }[mode]();
  const programBytes = new SharedArrayBuffer(source.byteLength);
  new Uint8Array(programBytes).set(new Uint8Array(source));
  const pid = 71;
  const memory = new WebAssembly.Memory({ initial: 4, maximum: 4, shared: true });
  const channelOffset = 2 * 65_536;
  const view = new DataView(memory.buffer);
  const messages: WorkerToHostMessage[] = [];
  const syscalls: { number: number; arg0: number }[] = [];
  const wait = Atomics.wait;
  // This fixture owns a synchronous channel peer. The real worker still
  // performs import construction, Wasm execution and terminal reporting.
  Atomics.wait = () => {
    const number = view.getUint32(channelOffset + CH_SYSCALL, true);
    syscalls.push({ number, arg0: Number(view.getBigInt64(channelOffset + CH_ARGS, true)) });
    const result = number === ABI_SYSCALLS.Readv ? 9007199254740993n : 0n;
    view.setBigInt64(channelOffset + CH_RETURN, result, true);
    return "not-equal";
  };
  try {
    await centralizedWorkerMain({
      postMessage(message: WorkerToHostMessage) {
        messages.push(message);
        if (exitMarker && message.type === "ready") {
          view.setUint32(channelOffset + CH_SIG_SIGNUM, 9, true);
          view.setUint32(channelOffset + CH_SIG_SI_CODE, EXIT_RETIRE_SIGNAL_CODE, true);
        }
      },
    } as unknown as Parameters<typeof centralizedWorkerMain>[0], {
      type: "centralized_init", pid, memory, channelOffset, programBytes, secureExec: false, syscallSubmit: UNUSED_SYSCALL_SUBMIT, forkResumeStatus: new SharedArrayBuffer(4),
    });
  } finally {
    Atomics.wait = wait;
  }
  return { messages, syscalls };
}

export function runExceptionReplayGuest(recipeId: number) {
  const failures = new ProcessImportFailures(() => false);
  const tokens = new ForkExternrefTokenCache(1);
  const registry = new ForkActivationRegistry(
    new WebAssembly.Memory({ initial: 1 }),
    new ForkExternrefTokenRecipeProvider(tokens),
    "test activation",
  );
  // The host can intentionally replay a value whose class is RuntimeError.
  const replayed = new WebAssembly.RuntimeError("deliberate replay");
  const broker = new ForkExceptionBroker(registry, "test broker", () => ({
    exceptionOwner(id) {
      if (id !== 1) throw new Error(`unknown exception recipe ${id}`);
      return FORK_HOST_EXCEPTION_ACTIVATION_ID;
    },
    materializeHostException: () => replayed,
  }));
  const env = buildForkExceptionImports({
    activationId: 0, ptrWidth: 4, registry, broker, onFailure: failures.trap,
    provider: () => { throw new Error("this recipe does not use an activation provider"); },
  });
  const runtime = new ForkHostImportWorkerRuntime({
    mailbox: createForkExternrefImportMailbox({ params: 0, results: 0 }),
    senderId: 1, ownerImports: [],
  }, 71, 1, tokens, () => {});
  const bytes = guestBytes("env", FORK_EXCEPTION_BROKER_THROW_RECIPE_IMPORT, [recipeId], { returnsCatchResult: true });
  const imports = runtime.routeImportObject(readWasmFunctionImports(bytes), { env });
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
