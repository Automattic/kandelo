import { nodeNativeSourceMemoryAllowances } from "./fixtures/node-native-source-memory-authorities";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  HOST_INTERCEPTED_SYSCALLS,
  POSIX_ARG_MAX_BYTES,
  POSIX_IOV_MAX,
  POSIX_PATH_MAX_BYTES,
  PROCESS_STARTUP_MAX_ARGV_COUNT,
  PROCESS_STARTUP_MAX_ENVP_COUNT,
  SELECT_FD_SET_BYTES,
  SELECT_FD_SETSIZE,
  SPAWN_ATTR_RESETIDS,
  SPAWN_ATTR_SETPGROUP,
  SPAWN_ATTR_SETSCHEDPARAM,
  SPAWN_ATTR_SETSCHEDULER,
  SPAWN_ATTR_SETSID,
  SPAWN_ATTR_SETSIGDEF,
  SPAWN_ATTR_SETSIGMASK,
  SPAWN_ATTR_USEVFORK,
  SPAWN_MAX_ACTION_COUNT,
  SPAWN_MAX_ARGV_COUNT,
  SPAWN_MAX_ENVP_COUNT,
  SPAWN_WIRE_ACTION_FD_OFFSET,
  SPAWN_WIRE_ACTION_MODE_OFFSET,
  SPAWN_WIRE_ACTION_NEWFD_OFFSET,
  SPAWN_WIRE_ACTION_OFLAG_OFFSET,
  SPAWN_WIRE_ACTION_OP_OFFSET,
  SPAWN_WIRE_ACTION_PATH_LEN_OFFSET,
  SPAWN_WIRE_ACTION_PATH_OFF_OFFSET,
  SPAWN_WIRE_ACTION_RECORD_BYTES,
  SPAWN_WIRE_HEADER_ACTION_COUNT_OFFSET,
  SPAWN_WIRE_HEADER_ARGC_OFFSET,
  SPAWN_WIRE_HEADER_ATTR_FLAGS_OFFSET,
  SPAWN_WIRE_HEADER_BYTES,
  SPAWN_WIRE_HEADER_ENVC_OFFSET,
  SPAWN_WIRE_HEADER_PAD_OFFSET,
  SPAWN_WIRE_HEADER_PGRP_OFFSET,
  SPAWN_WIRE_HEADER_SIGDEF_OFFSET,
  SPAWN_WIRE_HEADER_SIGMASK_OFFSET,
  SPAWN_WIRE_MAX_BYTES,
  SPAWN_WIRE_OP_CHDIR,
  SPAWN_WIRE_OP_CLOSE,
  SPAWN_WIRE_OP_DUP2,
  SPAWN_WIRE_OP_FCHDIR,
  SPAWN_WIRE_OP_OPEN,
  SPAWN_WIRE_STRING_OFFSET_BYTES,
} from "../src/generated/abi";
import {
  KERNEL_SCRATCH_EXPORT_NAMES,
  kernelScratchNullablePointerArguments,
  kernelScratchRequiredPointerArguments,
  type KernelScratchExportName,
} from "../src/kernel-scratch";
import {
  auditWasmMemoryWrites,
  formatAuditFailures,
  repositoryRuntimeSourceFiles,
  type AuditAllowance,
  type OwnershipSeed,
} from "./support/wasm-memory-write-audit";
import {
  auditKernelEntryContext,
  formatKernelEntryContextViolations,
} from "./support/kernel-entry-context-audit";
const platformLimitsHeader = readFileSync(
  new URL(
    "../../libc/musl-overlay/include/bits/kandelo_limits.h",
    import.meta.url,
  ),
  "utf8",
);
const publicLimitsHeader = readFileSync(
  new URL("../../libc/musl-overlay/include/limits.h", import.meta.url),
  "utf8",
);
const processLayoutsHeader = readFileSync(
  new URL(
    "../../libc/musl-overlay/include/bits/kandelo_process_layouts.h",
    import.meta.url,
  ),
  "utf8",
);
const processNativeLayoutsSource = readFileSync(
  new URL("../../tests/abi/process-native-layouts.c", import.meta.url),
  "utf8",
);
const spawnContractHeader = readFileSync(
  new URL(
    "../../libc/musl-overlay/src/process/wasm32posix/spawn_contract.h",
    import.meta.url,
  ),
  "utf8",
);
const buildMuslSource = readFileSync(
  new URL("../../scripts/build-musl.sh", import.meta.url),
  "utf8",
);
const installOverlayHeadersSource = readFileSync(
  new URL("../../scripts/install-overlay-headers.sh", import.meta.url),
  "utf8",
);
const muslSpawnSource = readFileSync(
  new URL(
    "../../libc/musl-overlay/src/process/wasm32posix/posix_spawn.c",
    import.meta.url,
  ),
  "utf8",
);
const kernelSpawnSource = readFileSync(
  new URL("../../crates/runtime-core/src/spawn.rs", import.meta.url),
  "utf8",
);
const kernelWasmApiSource = readFileSync(
  new URL("../../crates/kernel/src/wasm_api.rs", import.meta.url),
  "utf8",
);
const legacySyscallImportsSource = readFileSync(
  new URL("../../libc/glue/syscall_imports.h", import.meta.url),
  "utf8",
);
const legacySyscallGlueSource = readFileSync(
  new URL("../../libc/glue/syscall_glue.c", import.meta.url),
  "utf8",
);
const abiSnapshotSource = readFileSync(
  new URL("../../abi/snapshot.json", import.meta.url),
  "utf8",
);
function kernelExportNamesFromSnapshot(source: string): Set<string> {
  const snapshot = JSON.parse(source) as unknown;
  if (
    snapshot === null ||
    typeof snapshot !== "object" ||
    !("kernel_exports" in snapshot) ||
    !Array.isArray(snapshot.kernel_exports)
  ) {
    throw new Error("ABI snapshot kernel_exports must be an array");
  }
  const names = snapshot.kernel_exports.map((entry, index) => {
    if (
      entry === null ||
      typeof entry !== "object" ||
      !("name" in entry) ||
      typeof entry.name !== "string" ||
      entry.name.length === 0
    ) {
      throw new Error(
        `ABI snapshot kernel_exports[${index}] has no exact name`,
      );
    }
    return entry.name;
  });
  const uniqueNames = new Set(names);
  if (uniqueNames.size !== names.length) {
    throw new Error("ABI snapshot kernel_exports contains duplicate names");
  }
  return uniqueNames;
}

function kernelExportSignatureFromSnapshot(
  source: string,
  exportName: string,
): string {
  const snapshot = JSON.parse(source) as {
    kernel_exports?: Array<{ name?: unknown; signature?: unknown }>;
  };
  const matches = (snapshot.kernel_exports ?? []).filter(
    (entry) => entry.name === exportName,
  );
  if (matches.length !== 1 || typeof matches[0].signature !== "string") {
    throw new Error(`missing exact ABI signature for ${exportName}`);
  }
  return matches[0].signature;
}

function cFunctionArgumentCount(source: string, functionName: string): number {
  const marker = `${functionName}(`;
  const offsets: number[] = [];
  let searchOffset = 0;
  while (searchOffset < source.length) {
    const candidateOffset = source.indexOf(marker, searchOffset);
    if (candidateOffset < 0) break;
    offsets.push(candidateOffset + functionName.length);
    searchOffset = candidateOffset + marker.length;
  }
  if (offsets.length !== 1) {
    throw new Error(
      `${functionName} must have one exact C declaration or call, found ${offsets.length}`,
    );
  }

  const open = offsets[0];
  let depth = 0;
  let argumentCount = 0;
  let sawArgumentToken = false;
  for (let offset = open; offset < source.length; offset++) {
    const char = source[offset];
    if (char === "(") {
      depth++;
      if (depth > 1) sawArgumentToken = true;
      continue;
    }
    if (char === ")") {
      depth--;
      if (depth === 0) return sawArgumentToken ? argumentCount + 1 : 0;
      sawArgumentToken = true;
      continue;
    }
    if (depth === 1 && char === ",") {
      argumentCount++;
      continue;
    }
    if (depth === 1 && !/\s/.test(char)) sawArgumentToken = true;
  }
  throw new Error(`unterminated C argument list for ${functionName}`);
}
const abiKernelExportNames = kernelExportNamesFromSnapshot(abiSnapshotSource);
const hostKernelWorkerSource = readFileSync(
  new URL("../src/kernel-worker.ts", import.meta.url),
  "utf8",
);
const hostKernelSource = readFileSync(
  new URL("../src/kernel.ts", import.meta.url),
  "utf8",
);
const kernelScratchSource = readFileSync(
  new URL("../src/kernel-scratch.ts", import.meta.url),
  "utf8",
);
const kernelEntryGateSource = readFileSync(
  new URL("../src/kernel-entry-gate.ts", import.meta.url),
  "utf8",
);
const hostIndexSource = readFileSync(
  new URL("../src/index.ts", import.meta.url),
  "utf8",
);

const repoRoot = fileURLToPath(new URL("../..", import.meta.url));

interface RustKernelExportParameter {
  readonly name: string;
  readonly type: string;
}

function rustKernelExportParameters(
  source: string,
  exportName: string,
): RustKernelExportParameter[] {
  const declaration = `pub extern "C" fn ${exportName}`;
  const declarationOffsets: number[] = [];
  let searchOffset = 0;
  while (searchOffset < source.length) {
    const candidateOffset = source.indexOf(declaration, searchOffset);
    if (candidateOffset < 0) break;
    const afterName = source[candidateOffset + declaration.length];
    if (afterName === "(" || /\s/.test(afterName)) {
      declarationOffsets.push(candidateOffset);
    }
    searchOffset = candidateOffset + declaration.length;
  }
  if (declarationOffsets.length === 0) {
    throw new Error(`missing Rust declaration for ${exportName}`);
  }
  if (declarationOffsets.length !== 1) {
    throw new Error(`duplicate Rust declaration for ${exportName}`);
  }
  const declarationOffset = declarationOffsets[0];
  const open = source.indexOf("(", declarationOffset + declaration.length);
  if (open < 0) throw new Error(`missing parameter list for ${exportName}`);

  let close = -1;
  let depth = 0;
  for (let offset = open; offset < source.length; offset++) {
    const char = source[offset];
    if (char === "(") depth++;
    if (char === ")" && --depth === 0) {
      close = offset;
      break;
    }
  }
  if (close < 0)
    throw new Error(`unterminated parameter list for ${exportName}`);

  const parameters: string[] = [];
  let parameterStart = open + 1;
  let nested = 0;
  for (let offset = parameterStart; offset <= close; offset++) {
    const char = source[offset];
    if (char === "(" || char === "[" || char === "{" || char === "<") nested++;
    if (char === ")" || char === "]" || char === "}" || char === ">") nested--;
    if ((char === "," && nested === 0) || offset === close) {
      const parameter = source.slice(parameterStart, offset).trim();
      if (parameter) parameters.push(parameter);
      parameterStart = offset + 1;
    }
  }

  return parameters.map((parameter) => {
    const match = parameter.match(/^([A-Za-z_][A-Za-z0-9_]*)\s*:\s*([\s\S]+)$/);
    if (!match) {
      throw new Error(
        `cannot parse ${exportName} Rust parameter ${JSON.stringify(parameter)}`,
      );
    }
    return { name: match[1], type: match[2].trim() };
  });
}

function rustKernelScratchPointerIndexes(
  source: string,
  exportName: KernelScratchExportName,
): number[] {
  const parameters = rustKernelExportParameters(source, exportName);
  const pointerIndexes: number[] = [];
  parameters.forEach((parameter, index) => {
    const rawPointer = /^\*(?:const|mut)\s+/.test(parameter.type);
    const namedPointer = parameter.name.endsWith("_ptr");
    if (rawPointer && !namedPointer) {
      throw new Error(
        `${exportName} raw pointer parameter ${parameter.name} must use ` +
          "the _ptr suffix consumed by this drift contract",
      );
    }
    if (!namedPointer) return;
    if (!rawPointer && parameter.type !== "usize") {
      throw new Error(
        `${exportName} pointer parameter ${parameter.name} has ` +
          `unsupported Rust type ${parameter.type}`,
      );
    }
    const capacity = parameters[index + 1];
    if (
      capacity === undefined ||
      !/(?:len|capacity)$/.test(capacity.name) ||
      (capacity.type !== "u32" && capacity.type !== "usize")
    ) {
      throw new Error(
        `${exportName} pointer parameter ${parameter.name} must be ` +
          "followed by an explicit u32/usize length or capacity",
      );
    }
    pointerIndexes.push(index);
  });
  return pointerIndexes;
}

function assertKernelScratchPointerRoleContract(
  source: string,
  exportName: KernelScratchExportName,
): void {
  const required = [...kernelScratchRequiredPointerArguments(exportName)];
  const nullable = [...kernelScratchNullablePointerArguments(exportName)];
  const hostPointerIndexes = [...required, ...nullable].sort(
    (left, right) => left - right,
  );
  if (new Set(hostPointerIndexes).size !== hostPointerIndexes.length) {
    throw new Error(`${exportName} host pointer roles are not unique`);
  }
  const rustPointerIndexes = rustKernelScratchPointerIndexes(
    source,
    exportName,
  );
  if (
    hostPointerIndexes.length !== rustPointerIndexes.length ||
    hostPointerIndexes.some(
      (pointerIndex, index) => pointerIndex !== rustPointerIndexes[index],
    )
  ) {
    throw new Error(
      `${exportName} Rust/host pointer-role drift: Rust has ` +
        `[${rustPointerIndexes.join(", ")}], host has ` +
        `[${hostPointerIndexes.join(", ")}]`,
    );
  }
}

const ownershipSeeds: OwnershipSeed[] = [
  {
    declaration: "host/src/kernel-worker.ts::DirectKernelPreparation.memory",
    target: "value",
    owner: "kernel",
    form: "memory",
    why: "A direct preparation, and the attachment that extends it, carries the shared kernel linear memory to a process or spare Worker's own kernel instance. Every host access to it there must be reviewed like any other kernel-memory access.",
  },
  {
    declaration: 'host/src/group-memory-transport.ts::GroupMemoryTransport.#scratch',
    target: 'value', owner: 'kernel', form: 'scratch-region',
    why: 'This private bridge slot accepts only the exact region returned by the allocator ownership validator for its gated kernel generation. Every synchronous call consumes a fresh explicit entry scope.',
  },
  {
    declaration: 'host/src/group-memory-transport.ts::GroupMemoryEntry.instance',
    target: 'value', owner: 'kernel', form: 'instance',
    why: 'The bridge receives the same lexical entry and scoped kernel instance as KernelWorker helpers. It never retains this per-call instance or sends it into detached effects.',
  },
  {
    declaration: "host/src/kernel.ts::WasmPosixKernel.#memory",
    target: "value",
    owner: "kernel",
    form: "memory",
    why: "This private field is the kernel WebAssembly linear memory.",
  },
  {
    declaration: "host/src/kernel.ts::WasmPosixKernel.#instance",
    target: "value",
    owner: "kernel",
    form: "instance",
    why: "This private field is the instantiated kernel module whose exported memory aliases the kernel linear memory.",
  },
  {
    declaration: "host/src/kernel.ts::WasmPosixKernel.#createKernelMemory",
    target: "return",
    owner: "kernel",
    form: "memory",
    why: "This factory creates only the kernel WebAssembly linear memory.",
  },
  {
    declaration:
      "host/src/kernel-worker.ts::CentralizedKernelWorker.#kernelMemory",
    target: "value",
    owner: "kernel",
    form: "memory",
    why: "This worker field aliases only the dedicated kernel memory.",
  },
  {
    declaration:
      "host/src/kernel-worker.ts::CentralizedKernelWorker.#kernelInstance",
    target: "value",
    owner: "kernel",
    form: "instance",
    why: "This private field is the exact instantiated kernel module used by worker-side scratch consumers.",
  },
  {
    declaration:
      "host/src/kernel-worker.ts::CentralizedKernelWorker.#kernelInstanceForEntry",
    target: "return",
    owner: "kernel",
    form: "instance",
    why: "This selector returns the scoped kernel instance for an active entry or the worker's gated kernel instance.",
  },
  {
    declaration:
      "host/src/kernel-worker.ts::CentralizedKernelWorker.#scratchRegion",
    target: "value",
    owner: "kernel",
    form: "scratch-region",
    why: "This true-private slot may contain only the allocator-authenticated main kernel scratch region; the audit rejects every assignment that does not preserve that exact region provenance.",
  },
  {
    declaration:
      "host/src/kernel-worker.ts::CentralizedKernelWorker.#tcpScratchRegion",
    target: "value",
    owner: "kernel",
    form: "scratch-region",
    why: "This true-private slot may contain only the allocator-authenticated TCP kernel scratch region; the audit rejects every assignment that does not preserve that exact region provenance.",
  },
  {
    declaration: "host/src/process-memory.ts::createProcessMemory",
    target: "return",
    owner: "process-memory",
    form: "memory",
    why: "This factory creates caller-owned process memory, not kernel scratch.",
  },
  {
    declaration:
      "host/src/process-memory.ts::ProcessMemoryAllocator.createMemory",
    target: "return",
    owner: "process-memory",
    form: "memory",
    why: "The exact-ownership allocator creates and records only caller process memory, never kernel scratch.",
  },
  {
    declaration: "host/src/kernel-worker.ts::ChannelInfo.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "A syscall channel is stored in its caller process memory.",
  },
  {
    declaration: "host/src/kernel-worker.ts::ProcessRegistration.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "A process registration carries that process's own memory.",
  },
  {
    declaration: "host/src/kernel-worker.ts::ThreadChannelAttachment.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "A thread attachment carries its owning process memory.",
  },
  {
    declaration:
      "host/src/kernel-worker.ts::PendingThreadChannelAttachment.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "A pending thread attachment carries process memory.",
  },
  {
    // Both hosts used to declare their own `ProcessGenerationOwnership`, and
    // this seed named each copy. The interface now lives once in
    // `process-lifecycle.ts`, which both entries import, so one seed covers
    // the Node and browser process generations that previously needed two.
    declaration:
      "host/src/process-lifecycle.ts::ProcessGenerationOwnership.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "Each process generation, on either host, owns its exact guest process memory.",
  },
  {
    declaration:
      "host/src/worker-protocol.ts::CentralizedWorkerInitMessage.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "This worker ingress carries the newly launched process's own linear memory, never kernel scratch.",
  },
  {
    declaration:
      "host/src/worker-protocol.ts::CentralizedThreadInitMessage.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "This thread ingress carries the owning process's shared linear memory, never kernel scratch.",
  },
  {
    declaration: "host/src/browser-kernel-protocol.ts::FbBindMessage.pixels",
    target: "value",
    owner: "framebuffer",
    form: "buffer",
    why: "The browser receives fixed-size display pixels, independent of guest Wasm memory.",
  },
  {
    declaration: "host/src/wasi-shim.ts::WasiShim.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "The WASI shim operates on its guest process memory.",
  },
  {
    declaration:
      "host/src/fork-continuation.ts::LinkedForkContinuation.$param:memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "Fork continuation frames live in process memory.",
  },
  {
    declaration: "host/src/dylink.ts::LoadSharedLibraryOptions.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "Dynamic linking writes into the requesting process memory.",
  },
  {
    declaration:
      "host/src/thread-slots.ts::prepareThreadSlot.$param:memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "Thread control pages are allocations inside process memory.",
  },
  {
    declaration: "host/src/framebuffer/registry.ts::FbBinding.hostBuffer",
    target: "value",
    owner: "framebuffer",
    form: "view",
    why: "This view is host-owned framebuffer storage, not kernel memory.",
  },
  {
    declaration: "host/src/kernel-worker.ts::SharedMmapMapping.snapshot",
    target: "value",
    owner: "shared-memory",
    form: "view",
    why: "This host snapshot is separate from allocator-owned scratch.",
  },
];

const reviewedScalarKernelExportCall = (
  key: string,
  count?: number,
): AuditAllowance => ({
  key,
  disposition: "kernel-control",
  ...(count === undefined ? {} : { count }),
  // WHY: the generated snapshot makes every kernel export fail closed. Each
  // exact occurrence below was reviewed to carry only control scalars or
  // caller-address-space values: it neither borrows host-staged kernel memory
  // nor authorizes a Rust scratch reservation. A second/new call remains a
  // violation unless it receives its own review.
  why: "This exact generated-export call carries no host-staged kernel-memory borrow or scratch-reservation authority.",
});

const reviewedScalarKernelExportCalls: AuditAllowance[] = [
  // tests/kernel-sync/direct-kernel-check.mjs drives several instances of
  // the compiled kernel on one shared memory to check the kernel lock: it
  // takes and releases the lock, reads its holder, poisons it, and reads
  // the lock word's address for a test observer to wait on. Every call is
  // scalar in and out; the harness lends no kernel range or scratch.
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::k.kernel_direct_bkl_enter()", 2),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::k.kernel_direct_bkl_exit()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel.kernel_direct_bkl_enter()", 2),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel.kernel_direct_bkl_exit()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel2.kernel_direct_bkl_enter()", 2),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel2.kernel_direct_lock_holder()", 4),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel3.kernel_direct_bkl_addr()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::proc.kernel_direct_bkl_enter()", 2),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::proc.kernel_direct_poison_if_held(0)"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::proc2.kernel_direct_bkl_enter()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::proc3.kernel_direct_bkl_enter()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::proc3.kernel_direct_bkl_exit()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::unattached.kernel_direct_poison_if_held(0)"),
  reviewedScalarKernelExportCall("tests/kernel-sync/wasm-types.mjs::selfAttach::kernel-export-direct-use::k.kernel_direct_attach(desc)"),
  reviewedScalarKernelExportCall("tests/kernel-sync/wasm-types.mjs::selfAttach::kernel-export-direct-use::k.kernel_direct_thread_stack_top(desc)"),
  reviewedScalarKernelExportCall("tests/kernel-sync/wasm-types.mjs::selfAttach::kernel-export-direct-use::k.kernel_direct_thread_tls_block(desc)"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel2.kernel_direct_bkl_addr()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel2.kernel_direct_bkl_exit()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel2.kernel_direct_bkl_prepare_wait()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel2.kernel_direct_poison_if_holder(1)"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel2.kernel_direct_poison_if_holder(owner2 - 1)"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel2.kernel_direct_poison_if_holder(owner2)"),
  reviewedScalarKernelExportCall("tests/kernel-sync/wasm-types.mjs::selfAttach::kernel-export-direct-use::k.kernel_direct_self_attach(4096, k.__tls_size.value, k.__tls_align.value, pid, pid, owner)"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel5.kernel_create_process()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel5.kernel_direct_bkl_addr()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel5.kernel_direct_lock_holder()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::supervisor.kernel_direct_lock_holder()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::supervisor.kernel_direct_poison_if_holder(owner5)"),
  // In-thread kernel (direct-entry kernels, the shipped default): calls of
  // the kernel_direct_* exports, from the kernel Worker and from a process
  // Worker's own kernel instance.
  {
    key: "host/src/direct/direct-kernel-instance.ts::attachDirectKernel::kernel-export-direct-use::(kernel.kernel_direct_poison_if_held as (booting: number) => number)(0)",
    disposition: "kernel-control",
    why: "After a trap in this Worker: kernel_direct_poison_if_held (i32)->i32 takes a boot flag (0 here) and poisons the kernel lock if this thread holds it, touching only the lock's atomics; it returns 0 or 1. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::attachDirectKernel::kernel-export-direct-use::(kernel.kernel_direct_stat as (w: number) => number)(which)",
    disposition: "kernel-control",
    why: "kernel_direct_stat is (i32)->i32: a diagnostic counter selector in, its value out. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::attachDirectKernel.first::kernel-export-direct-use::syscall(chan)",
    disposition: "kernel-control",
    why: "The attaching call itself. kernel_direct_syscall is (i64)->i32: it takes the program's channel address in its own process memory and returns a DIRECT_* code. Rust reads and writes that channel through this process's bridge32 (bounds-checked in Wasm); no kernel pointer, borrowed range or scratch authority crosses the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::attachDirectKernel.first::kernel-export-direct-use::table.set(0, syscall as unknown as WebAssembly.ExportValue)",
    disposition: "kernel-control",
    why: "Stores this Worker's own kernel instance's kernel_direct_syscall export in the trampoline's one-slot table, so later calls go program to kernel with no JavaScript. The program reaches it only through the trampoline's call export, which passes the program's channel address. kernel_direct_syscall is (i64)->i32: it takes the program's channel address in its own process memory and returns a DIRECT_* code. Rust reads and writes that channel through this process's bridge32 (bounds-checked in Wasm); no kernel pointer, borrowed range or scratch authority crosses the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::debugSyscall::kernel-export-direct-use::direct(chan)",
    disposition: "kernel-control",
    why: "KANDELO_DIRECT_DEBUG only: the same call through a JavaScript wrapper that counts results. kernel_direct_syscall is (i64)->i32: it takes the program's channel address in its own process memory and returns a DIRECT_* code. Rust reads and writes that channel through this process's bridge32 (bounds-checked in Wasm); no kernel pointer, borrowed range or scratch authority crosses the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateAndAttach::kernel-export-direct-use::(kernel.kernel_direct_attach as (d: number) => number)(desc)",
    disposition: "kernel-control",
    why: "Takes the descriptor handle kernel_direct_self_attach returned and makes it this instance's current thread; it returns an i32 status. No other pointer, borrowed range or scratch authority crosses the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateAndAttach::kernel-export-direct-use::(kernel.kernel_direct_poison_if_held as (booting: number) => number)(1)",
    disposition: "kernel-control",
    why: "After a failed attach: kernel_direct_poison_if_held (i32)->i32 with the boot flag 1 poisons the kernel lock if the boot owner holds it, touching only the lock's atomics; it returns 0 or 1. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateAndAttach::kernel-export-direct-use::(kernel.kernel_direct_self_attach as (s: number, ts: number, ta: number, pid: number, tid: number, owner: number) => number)( directStackBytes(), tlsSize, tlsAlign, pid, tid, owner)",
    disposition: "kernel-control",
    why: "kernel_direct_self_attach runs on the boot stack under the boot-area word and takes only scalars: stack bytes, the kernel's TLS size and alignment, pid, tid and the owner generation id. Rust allocates the thread's descriptor and returns its kernel address, or 0 when it refuses the thread. The host treats that address as an opaque handle: it passes it only to kernel_direct_thread_stack_top, kernel_direct_thread_tls_block and kernel_direct_attach on this same instance, and never reads or writes kernel memory through it.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateAndAttach::kernel-export-direct-use::(kernel.kernel_direct_thread_stack_top as (d: number) => number)(desc)",
    disposition: "kernel-control",
    why: "Takes the descriptor handle kernel_direct_self_attach returned and returns the top of that descriptor's stack in kernel memory, which Rust allocated. The host stores it only in this instance's own __stack_pointer global; it never reads or writes kernel memory there.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateAndAttach::kernel-export-direct-use::(kernel.kernel_direct_thread_tls_block as (d: number) => number)(desc)",
    disposition: "kernel-control",
    why: "Takes the descriptor handle kernel_direct_self_attach returned and returns that descriptor's TLS block in kernel memory, which Rust allocated, or 0. The host passes it only to this instance's own __wasm_init_tls; it never reads or writes kernel memory there.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#armDirectDoorbell.listen::kernel-export-direct-use::takeExited?.()",
    disposition: "kernel-control",
    count: 2,
    why: "kernel_direct_take_exited is ()->i32: it returns the next pid a direct syscall ended, or 0, within the existing kernel entry. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#armDirectDoorbellAtInit::kernel-export-direct-use::address()",
    disposition: "kernel-control",
    why: "kernel_direct_doorbell_addr is ()->i32: the address of the kernel's static doorbell word. The host only range- and alignment-checks it and waits on that one word (the reviewed #armDirectDoorbell view); it never writes it.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#releaseDirectDescriptorsWithinKernelEntry::kernel-export-direct-use::release?.(owner)",
    disposition: "kernel-control",
    why: "kernel_direct_release_owner is (i32)->i32: a Worker generation id in, the count of descriptors Rust freed out, within the existing kernel entry. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.directStats::kernel-export-direct-use::stat(4)",
    disposition: "kernel-control",
    why: "kernel_direct_stat is (i32)->i32: a diagnostic counter selector in, its value out. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.directStats::kernel-export-direct-use::stat(5)",
    disposition: "kernel-control",
    why: "kernel_direct_stat is (i32)->i32: a diagnostic counter selector in, its value out. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.directStats::kernel-export-direct-use::stat(6)",
    disposition: "kernel-control",
    why: "kernel_direct_stat is (i32)->i32: a diagnostic counter selector in, its value out. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.directSyscallCounts::kernel-export-direct-use::counts(nr)",
    disposition: "kernel-control",
    why: "kernel_direct_syscall_counts is (i32)->i64: a syscall number in, its direct and fallback counts packed in one integer out, within the existing kernel entry. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#endInThreadSleep::kernel-export-direct-use::teardownTask?.(channel.pid, this.guestTidForChannel(channel))",
    disposition: "kernel-control",
    why: "kernel_direct_teardown_task is (i32,i32)->i32: a pid and tid in, within the existing kernel entry; Rust marks that task's descriptor, wakes it if it sleeps in a direct syscall, and returns 0 or 1 for whether it did. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.handleThreadCancel::kernel-export-direct-use::(this.#kernelInstanceForEntry(entry).exports.kernel_direct_cancel_task as ((pid: number, tid: number) => void) | undefined)?.(channel.pid, targetTid)",
    disposition: "kernel-control",
    why: "kernel_direct_cancel_task is (i32,i32)->(): a pid and tid in, within the existing kernel entry; Rust marks and wakes that task's descriptor if it sleeps in a direct syscall. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.constructor::kernel-export-direct-use::this.#directPoisonIfHolder?.(owner)",
    disposition: "kernel-control",
    why: "kernel_direct_poison_if_holder is (i32)->i32: a Worker generation id in; after that Worker is gone it poisons the kernel lock if the generation held it, touching only the lock's atomics, and returns 0 or 1. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.init::kernel-export-direct-use::enter()",
    disposition: "kernel-control",
    why: "kernel_direct_bkl_enter is ()->(): the kernel Worker takes the kernel lock (recursively) around its own kernel entry. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.init::kernel-export-direct-use::exit()",
    disposition: "kernel-control",
    why: "kernel_direct_bkl_exit is ()->(): the kernel Worker releases one level of the kernel lock at the end of its kernel entry. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.init::kernel-export-direct-use::setInterest(this.#directHostInterest() ? 1 : 0)",
    disposition: "kernel-control",
    why: "kernel_direct_set_host_interest is (i32)->(): a boolean, under the kernel lock at the end of the kernel Worker's outermost entry, telling direct entries whether it holds parked requests. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.init::kernel-export-direct-use::this.#directLockHolder = lockHolder as () => number",
    disposition: "kernel-control",
    why: "Keeps kernel_direct_lock_holder, a ()->i32 scalar export, for the reviewed call in the constructor's runtime access.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.init::kernel-export-direct-use::this.#directPoisonIfHolder = poisonIfHolder as (owner: number) => number",
    disposition: "kernel-control",
    why: "Keeps kernel_direct_poison_if_holder, an (i32)->i32 scalar export, for the reviewed call in the constructor's runtime access.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.rootfsResolutionKernel::kernel-export-direct-use::restart(request)",
    disposition: "kernel-control", count: 1,
    why: "Host49 kernel_resolve_restart takes one Rust-issued resolution request id and restarts its received count; it returns an i32 status. No kernel pointer, byte range or scratch reservation crosses the call.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.rootfsResolutionKernel::kernel-export-direct-use::end(request, status)",
    disposition: "kernel-control", count: 1,
    why: "Host49 kernel_resolve_end takes a Rust-issued request id and an i32 outcome (0 or a negated errno); Rust decides what the outcome means for the resource. It returns 0 or an errno; no pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#scheduleBackgroundStep::kernel-export-direct-use::step()",
    disposition: "kernel-control", count: 1,
    why: "Host49 kernel_background_step takes no arguments and runs one bounded step of Rust-owned background work, returning i32 flags. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#prepareMemoryGroupProgram::kernel-export-direct-use::(bind as CallableFunction)(ownerPid, target, image)",
    disposition: "kernel-control", count: 1,
    why: "kernel_launch_exec_target_bind_image takes three i32 control identities: owner PID, retained source target and retained implementation target. Rust reads the group from its own launch decision for that owner, and validates the same live owner, source digest and implementation admission before binding descriptors. No kernel pointer, byte range or scratch reservation crosses this exact synchronous lexical kernel entry; the return is an i32 status.",
  },


  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#isKernelProcessExitPublished::kernel-export-direct-use::readPublished(pid)",
    disposition: "kernel-control",
    count: 1,
    why: "Host20 reads Rust's existing exit-publication bit for one kernel PID under the same lexical entry as finalization. It returns only 0, 1 or ESRCH; no address, kernel-memory borrow or scratch authority crosses the call. This avoids retaining host PID tombstones after grouped exec image retirement.",
  },



  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.retireChannelHostWaits::kernel-export-direct-use::cancel(channel.pid, entropy.tid, entropy.token)",
    disposition: "kernel-control",
    why: "Retires only the exact PID/TID and opaque entropy cursor token during channel teardown. It accesses no guest memory or kernel scratch and is safe after image retirement.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.cancelUnexposedMemoryGroupReplica::kernel-export-direct-use::retire(receipt.pid, Number(receipt.generation & 0xffffffffn), Number(receipt.generation >> 32n))",
    disposition: "kernel-control",
    count: 1,
    why: "This exact (i32,i32,i32)->i32 export releases only Rust image custody identified by PID and both unsigned generation halves, after exact unexposed task cancellation. It borrows no kernel pointer or memory. Physical pages return only on status0; EBUSY retains the root.",
  },



  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#takeRootfsCompactionRequest::kernel-export-direct-use::take?.()",
    disposition: "kernel-control",
    count: 1,
    why: "This exact export takes no arguments and consumes only a boolean maintenance request within the current entry. Its i32 result contains no pointer, borrowed range or allocator authority.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#finishOwnedResourceMapping::kernel-export-direct-use::finish( channel.pid, this.guestTidForChannel(channel), token, transaction, errno, )",
    disposition: "kernel-control",
    count: 1,
    why: "This exact optional export takes PID, TID, opaque resource token, u64 transaction and errno, then returns i32 status. These five scalars finish the already-reserved mapping; none is a kernel-memory pointer, borrowed byte range or scratch allocator authority. Actual normal kernel export signature is (i32,i32,i32,i64,i32)->i32.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.setKgpuRenderer::kernel-export-direct-use::set(available ? 1 : 0)",
    disposition: "kernel-control",
    count: 1,
    why: "kernel_kgpu_set_renderer is (i32)->() and takes one boolean scalar inside an immediate entry. No kernel pointer, borrowed range or scratch authority crosses it.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#applySyscallTraceSwitch::kernel-export-direct-use::set(wanted ? 1 : 0)",
    disposition: "kernel-control",
    count: 1,
    why: "kernel_syscall_trace_set is (i32)->() and takes one boolean scalar inside a run-or-deferred entry; turning the trace off clears Rust's ring. No kernel pointer, borrowed range or scratch authority crosses it.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#traceChannelSyscallWithinKernelEntry::kernel-export-direct-use::trace( channel.pid, this.guestTidForChannel(channel), syscallNr, lo(args[0]), hi(args[0]), lo(args[1]), hi(args[1]), lo(args[2]), hi(args[2]), lo(args[3]), hi(args[3]), lo(args[4]), hi(args[4]), lo(args[5]), hi(args[5]), )",
    disposition: "kernel-control",
    count: 1,
    why: "kernel_trace_syscall is (i32 x15)->() inside the syscall's own entry: PID, TID, syscall number and the six program-visible argument words as unsigned halves. Pointer arguments are guest addresses the kernel reads through proc_read_bytes, never kernel memory; no borrowed range or scratch authority crosses it.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#deactivateProcessWithinKernelEntry::kernel-export-direct-use::forget(pid)",
    disposition: "kernel-control",
    count: 1,
    why: "kernel_syscall_history_forget is (i32)->() inside the deactivating entry: it drops Rust's syscall history for one PID after the registration goes. No kernel pointer, borrowed range or scratch authority crosses it.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.setKmsDisplaySize::kernel-export-direct-use::report(crtc_id, w, h, maxW, maxH, mmW, mmH, flags)",
    disposition: "kernel-control",
    count: 1,
    why: "kernel_kms_report_display is (i32 x8)->(i32) inside a deferred entry: the host reports display facts as scalars and Rust answers the derived mode packed in one scalar. No kernel pointer, borrowed range or scratch authority crosses it.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.watchdogKgpu::kernel-export-direct-use::watchdog()",
    disposition: "kernel-control",
    count: 1,
    why: "kernel_kgpu_watchdog is ()->(i32) inside an immediate entry: it reads the kernel's clock and answers a scalar. No kernel pointer, borrowed range or scratch authority crosses it.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.setKgpuDisplay::kernel-export-direct-use::set(1)",
    disposition: "kernel-control",
    count: 1,
    why: "kernel_kgpu_set_display is (i32)->() and takes one boolean scalar inside an immediate entry. No kernel pointer, borrowed range or scratch authority crosses it.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.kgpuExecutorReady::kernel-export-direct-use::ready()",
    disposition: "kernel-control",
    count: 1,
    why: "kernel_kgpu_executor_ready is ()->() inside an immediate entry: it tells the kernel a display-only GPU worker serves, and the kernel queues its replay. No kernel pointer, borrowed range or scratch authority crosses it.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.devicePinnedFrames::kernel-export-direct-use::count()",
    disposition: "kernel-control",
    count: 1,
    why: "kernel_device_pinned_frames is ()->i32 and returns one inspection count inside an immediate entry. No kernel pointer, borrowed range or scratch authority crosses it.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.inspectMemoryGroupUsage::kernel-export-direct-use::pinned()",
    disposition: "kernel-control",
    count: 1,
    why: "kernel_device_pinned_frames is ()->i32; usage inspection reads its one count in the same immediate entry as the storage snapshot. No kernel pointer, borrowed range or scratch authority crosses it.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.resetKgpu::kernel-export-direct-use::reset()",
    disposition: "kernel-control",
    count: 1,
    why: "kernel_kgpu_reset is ()->() and runs inside an immediate entry the GPU host issues only after its worker is proven gone (R15). It takes and returns nothing, so no kernel pointer, borrowed range or scratch authority crosses it.",
  },
  // Kandelo exchange control calls: scalars in, a scalar status out; every
  // pointer-bearing exchange export goes through KernelScratchLease.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#drainAndProcessWakeupEventsWithinKernelEntry::kernel-export-direct-use::takePending?.()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#initExchange::kernel-export-direct-use::init(nonce[0]!, nonce[1]!)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#initExchange::kernel-export-direct-use::configure(limit >>> 0, Math.floor(limit / 0x1_0000_0000))",
  ),
  reviewedScalarKernelExportCall(
    'host/src/kernel-worker.ts::CentralizedKernelWorker.#initExchange::kernel-export-direct-use::configureActivation(this.#exchangeActivation === "on-demand" ? 1 : 0)',
  ),
  // kernel_settle_wakeup_events is ()->i32: it settles parked waits and returns
  // the count of queued wake records within the existing kernel entry. It
  // accepts no pointer and borrows no kernel memory.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#drainAndProcessWakeupEventsWithinKernelEntry::kernel-export-direct-use::settleFn()",
  ),
  // The coalesced PTY notification consumes a boolean within the existing
  // kernel entry; it accepts no pointer and borrows no kernel memory.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#drainAndProcessWakeupEventsWithinKernelEntry::kernel-export-direct-use::takePtyReadiness?.()",
  ),
  // kernel_signal_dequeue_has_work is (i32,i32)->i32: a pid and tid in, a boolean
  // out, within the existing kernel entry. It accepts no pointer and borrows no
  // kernel memory; the dequeue it guards still goes through KernelScratchLease.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#dequeueSignalForDelivery::kernel-export-direct-use::hasWork(channel.pid, tid)",
  ),
  // kernel_signal_suppress_restart is (i32,i32)->i32: a pid and tid in, a
  // status out, within the dequeue's kernel entry. It marks the newest handler
  // frame and accepts no pointer or borrowed kernel memory.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#suppressSignalRestart::kernel-export-direct-use::suppress(channel.pid, this.guestTidForChannel(channel))",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#tcpConnectionIdWithinKernelEntry::kernel-export-direct-use::identify(recvPipeIdx, recvPipeIdx + 1)",
  ),
  // The routed peer reset reports only owned pipe IDs, a token and a drain flag.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#reportTcpPeerResetWithinKernelEntry::kernel-export-direct-use::report(recvPipeIdx, recvPipeIdx + 1, connectionId, Number(drained))",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#startIncomingVirtualTcpConnectionPump.pumpHostPhase::kernel-export-direct-use::reset(recvPipeIdx, sendPipeIdx, connectionId)",
  ),
  reviewedScalarKernelExportCall(
    "apps/browser-demos/test/fixtures/reusable-kernel-export-stack-worker.ts::runProbe::kernel-export-direct-use::exports.kernel_create_process()",
  ),
  reviewedScalarKernelExportCall(
    "apps/browser-demos/test/fixtures/reusable-kernel-export-stack-worker.ts::runProbe::kernel-export-direct-use::exports.kernel_commit_process_exit(0)",
  ),
  reviewedScalarKernelExportCall(
    "apps/browser-demos/test/fixtures/reusable-kernel-export-stack-worker.ts::runProbe::kernel-export-direct-use::exports.kernel_get_stack_pointer()",
    3,
  ),
  reviewedScalarKernelExportCall(
    "apps/browser-demos/test/fixtures/reusable-kernel-export-stack-worker.ts::runProbe::kernel-export-direct-use::exports.kernel_reap_process(pid)",
  ),
  reviewedScalarKernelExportCall(
    "apps/browser-demos/test/fixtures/reusable-kernel-export-stack-worker.ts::runProbe::kernel-export-direct-use::exports.kernel_set_current_tid(pid, pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#attachThreadChannelWithinKernelEntry::kernel-export-direct-use::setMaxAddr(pid, this.toKernelPtr(tlsPageAddr))",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#bindKernelTid::kernel-export-direct-use::setTid(pid, tid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#captureBlockingRetryDisposition::kernel-export-direct-use::getTimeout( channel.pid, origArgs[0]!, timeoutDirection, )",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#captureBlockingRetryDisposition::kernel-export-direct-use::isFdNonblock(channel.pid, fd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#completeSuccessfulSpawnWithinKernelEntry::kernel-export-direct-use::publishSpawnChild(parentPid, childPid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#createTestAuthority::kernel-export-direct-use::forkProcess( parentPid, callerTid, PROCESS_FORK_MODE_FORK, )",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.firePosixTimer::kernel-export-direct-use::fire(pid, timerId)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#getProcessExitSignal::kernel-export-direct-use::getExitSignal(pid)",
  ),
  // kernel_image_request is (i32,i64)->i32: a PID and an image generation
  // in, Rust's classification of a request from that image out, within the
  // existing kernel entry. No pointer or scratch authority crosses it; the
  // host then publishes only the retirement marker on the channel.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#answerReplacedImageRequestWithinKernelEntry::kernel-export-direct-use::decide(channel.pid, generation)",
    1,
  ),
  // kernel_publish_process_exit takes a u32 process ID and returns an i32
  // status/signal count. Reaping stays inside Rust; no host-staged kernel
  // memory is borrowed. The scalar signature is checked below.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#publishKernelProcessExit::kernel-export-direct-use::publish(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#generateHostSignalWithinKernelEntry::kernel-export-direct-use::generateHostSignal(targetPid, signum)",
  ),
  // The kernel's shared-mapping table (SysV attachments and kernel-file
  // MAP_SHARED): one `#ksm*` method per entry point, so each export is
  // resolved by its literal name and called in exactly one reviewed place.
  // Every argument is a scalar the caller already holds -- a pid, a segment
  // id, a descriptor, a byte length, a flag, a process address or length as
  // `bigint`, or a `KernelPointer` produced by `toKernelPtr` from an address
  // the kernel itself returned. None of them lends a host-owned buffer, so
  // none needs a scratch lease.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmAnonymousTrack::kernel-export-direct-use::anonymousTrack(pid, addr, len, writable, memoryLen)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmFileTrack::kernel-export-direct-use::fileTrack(pid, addr, fd, len, fileOffset, writable, memoryLen)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmFlush::kernel-export-direct-use::flush(pid, addr, len)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmInherit::kernel-export-direct-use::inherit(parentPid, childPid, childMemoryLen)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmPrepareWrite::kernel-export-direct-use::prepareWrite(pid, addr, len)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmProcessCount::kernel-export-direct-use::processCount(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmProtect::kernel-export-direct-use::protect(pid, addr, len, writable)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmReleaseProcess::kernel-export-direct-use::releaseProcess(pid, publish, detach)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmRemap::kernel-export-direct-use::remap(pid, oldAddr, newAddr, newLen)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmSyncProcess::kernel-export-direct-use::syncProcess(pid, force)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmSysvDropMapping::kernel-export-direct-use::sysvDropMapping(pid, addr, segId, size)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmSysvSyncSegment::kernel-export-direct-use::sysvSyncSegment(segId)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmSysvTrack::kernel-export-direct-use::sysvTrack(pid, addr, segId, size, readOnly)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#ksmUnmap::kernel-export-direct-use::unmap(pid, addr, len)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#injectIncomingVirtualTcpConnection::kernel-export-direct-use::( this.#kernelInstanceForEntry(entry).exports.kernel_inject_connection as ( pid: number, listenerFd: number, a: number, b: number, c: number, d: number, port: number, local: number, ) => number )( target.pid, target.fd, remoteAddr[0], remoteAddr[1], remoteAddr[2], remoteAddr[3], remotePort, ((localAddr[0] << 24) | (localAddr[1] << 16) | (localAddr[2] << 8) | localAddr[3]) >>> 0, )",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#kernelThreadHasDeliverable::kernel-export-direct-use::threadHasDeliverable(pid, tid)",
  ),
  // Scalar in, scalar out: installs a host stdin pipe for pid and returns
  // the pipe index or a negative errno. No kernel memory crosses the call.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.installHostStdinPipe::kernel-export-direct-use::install(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#enableRootfsPersistence::kernel-pointer-export-bypass::enable(lengthLo, lengthHi)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#enableRootfsPersistence::kernel-pointer-export-bypass::enable(lengthLo, lengthHi, checkpointEnd! >>> 0, Math.floor(checkpointEnd! / 0x1_0000_0000))",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#enableRootfsPersistence::kernel-export-direct-use::pristine()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.convertUnindexedRootfsPersistence::kernel-pointer-export-bypass::convert()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-export-direct-use::setMetadataBudget(metadataBudgetBytes)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-export-direct-use::setJournalBudget(journalBudgetBytes)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-export-direct-use::setIoBudget(ioBudgetBytes)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-export-direct-use::supportsStatLease()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-export-direct-use::rootfsFormatVersion()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.rootfsJournalStateMemory::kernel-export-direct-use::used()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.rootfsJournalStateMemory::kernel-export-direct-use::pressure()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.rootfsIoMemory::kernel-export-direct-use::used()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.rootfsIoMemory::kernel-export-direct-use::limit()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#handleSyscallInner::kernel-export-direct-use::sync()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.prepareRootfsPersistenceCompaction::kernel-export-direct-use::prepare(targetSlot)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.checkpointPreparedRootfsPersistence::kernel-export-direct-use::checkpoint(indexSlot)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.activateRootfsPersistenceCompaction::kernel-export-direct-use::activate()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.cancelRootfsPersistenceCompaction::kernel-export-direct-use::cancel()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.syncRootfsPersistence::kernel-export-direct-use::sync()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#killAllBlockedForTeardownWithinKernelEntry::kernel-export-direct-use::getExitStatus(registration.pid)",
  ),
  // Same read as the sibling above, from the single-process teardown path
  // added with the Safari/iOS machine-switch fix (PR #1410): a pid in, an
  // exit-status scalar out, so the kernel can skip a process it already
  // marked Exited.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#killBlockedProcessForTeardownWithinKernelEntry::kernel-export-direct-use::getExitStatus(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#notifyThreadExitWithinKernelEntry::kernel-export-direct-use::threadExit(pid, tid, threadRan ? 1 : 0)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#pickKernelSignalTargetTid::kernel-export-direct-use::pickSignalTarget(pid, signum)",
  ),
  // A pid and the guest-memory offset of its main channel in, a status out:
  // the address is guest memory the kernel reads later through
  // host_proc_read_bytes, never a kernel-memory pointer.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#registerProcess::kernel-export-direct-use::setMainChannel(pid, BigInt(stableChannelOffsets[0]!))",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#registerProcess::kernel-export-direct-use::admitPsync(pid)",
  ),
  // Kernel-owned waits (wait_park): no arguments, a relative deadline in
  // nanoseconds (or -1) out.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#settleKernelWaitsWithinKernelEntry::kernel-export-direct-use::(this.#kernelInstanceForEntry(entry).exports .kernel_wait_next_timeout_ns as () => bigint)()",
  ),
  // After a park: no arguments; -2 (collect now) or the same deadline.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#handleSyscallInner::kernel-export-direct-use::(this.#kernelInstanceForEntry(entry).exports .kernel_wait_park_followup as (() => bigint) | undefined)?.()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#prepareTcpListenerRegistration::kernel-export-direct-use::getAcceptWake?.(pid, fd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#releaseBlockingRetrySnapshot::kernel-export-direct-use::release( channel.pid, this.guestTidForChannel(channel), snapshot.retryToken, )",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#reconcilePcmTransport::kernel-export-direct-use::reconcile()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#rememberBlockingRetrySnapshot::kernel-export-direct-use::tokenForRetry( channel.pid, this.guestTidForChannel(channel), snapshot.syscallNr, )",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#removeFromKernelProcessTableWithinKernelEntry::kernel-export-direct-use::removeProcess(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#replaceProcessMetadataWithinKernelEntry::kernel-export-direct-use::begin(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#replaceProcessMetadataWithinKernelEntry::kernel-export-direct-use::cancel(pid, token)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#replaceProcessMetadataWithinKernelEntry::kernel-export-direct-use::commit(pid, token)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#reserveHostRegionAtWithinKernelEntry::kernel-export-direct-use::reserveHostRegionAtFn( pid, this.toKernelPtr(request.pointer), this.toKernelPtr(request.length), )",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#threadLaunchFailedWithinKernelEntry::kernel-export-direct-use::launchFailed(pid, tid, slotInUse ? 1 : 0)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#giveBackThreadSlotWithinKernelEntry::kernel-export-direct-use::giveBack(pid, slot)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#registerProcess::kernel-export-direct-use::configure( pid, threadSlots.threads, BigInt(threadSlots.tlsByteLength), BigInt(threadSlots.tlsAlignment), )",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#setPointerWidthWithinKernelEntry::kernel-export-direct-use::setPointerWidthFn(pid, pointerWidth)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#retireKernelWaitsForProcess::kernel-export-direct-use::retire(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#waitRemainingMsForHandle::kernel-export-direct-use::remaining(handle)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.closeWaitDeadline::kernel-export-direct-use::close(handle)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.waitRemainingMs::kernel-export-direct-use::open( channel.pid, this.guestTidForChannel(channel) ?? 0, kind, BigInt(Math.floor(timeoutMs)), )",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::enableKernelWaitQueue::kernel-export-direct-use::fn(1)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#resolveExecListenerFdWithinKernelEntry::kernel-export-direct-use::fdIsOpen(pid, oldFd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#resolveExecListenerFdWithinKernelEntry::kernel-export-direct-use::findListenerFd?.(pid, wakeIdx)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#resolveExecListenerFdWithinKernelEntry::kernel-export-direct-use::getAcceptWake(pid, fd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#resolveExecListenerFdWithinKernelEntry::kernel-export-direct-use::getAcceptWake(pid, oldFd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#retireBlockingRetryCaptureAfterExitedProcess::kernel-export-direct-use::getState(channel.pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#rollbackIpcShmatWithinKernelEntry::kernel-export-direct-use::kernelShmdt(channel.pid, shmid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#setBrkBaseWithinKernelEntry::kernel-export-direct-use::setBrkBaseFn(pid, this.toKernelPtr(addr))",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#setBrkLimitWithinKernelEntry::kernel-export-direct-use::setBrkLimitFn(pid, this.toKernelPtr(brkLimit))",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#setCredentialsWithinKernelEntry::kernel-export-direct-use::direct(pid, uid, gid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#setMaxAddrWithinKernelEntry::kernel-export-direct-use::setMaxAddrFn(pid, this.toKernelPtr(maxAddr))",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#setMmapBaseWithinKernelEntry::kernel-export-direct-use::setMmapBaseFn(pid, this.toKernelPtr(mmapBase))",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#setupPtyWithinKernelEntry::kernel-export-direct-use::kernelPtyCreate(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#snapshotExecTcpListenerWakeIdsWithinKernelEntry::kernel-export-direct-use::getAcceptWake(pid, fd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#snapshotExecTcpListenerWakeIdsWithinKernelEntry::kernel-export-direct-use::getAcceptWake(pid, target.fd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#startProcessWorkerWhenRunnableWithinKernelEntry::kernel-export-direct-use::getState(pid)",
    2,
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.claimPcmTransport::kernel-export-direct-use::claimFn(PcmTransportMode.SharedClock)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.claimPcmTransport::kernel-export-direct-use::lenFn()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.createProcess::kernel-export-direct-use::createProcess(stdinKind, stdoutKind, stderrKind)",
  ),
  // Group admission uses only u32 budgets/identities and exact generation
  // halves. These calls lend no kernel pointers; record-bearing exports
  // remain scoped KernelScratchLease calls with their own capacity proofs.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#memoryGroupAdmissionAvailable::kernel-export-direct-use::capabilities()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#memoryGroupAdmissionAvailable::kernel-export-direct-use::protocol()",
  ),
  // Mapping capability and commit/cancel carry only scalar identities and
  // both u32 halves of a validated opaque token. Preparation/validation records
  // still borrow disjoint capacity-proved ranges through KernelScratchLease.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#beginGroupMapping::kernel-export-direct-use::capabilities()",
  ),
  // An i64 result carries a memory32 committed break or negative errno; no
  // borrowed pointer or metadata mutation is involved in a heap query.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#readGroupMemoryBreak::kernel-export-direct-use::getBreak(pid, tid)",
  ),
  // The machine budget: an i64 byte total, a group count and platform flag
  // bits. Rust validates them and returns a status.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.configureMemoryGroupMachine::kernel-export-direct-use::(configure as CallableFunction)(BigInt(totalBytes), maximumGroups, platformFlags)",
  ),
  // Rust's launch decisions for a scalar PID and retained target: the group
  // a launch runs in, or none. The host borrows nothing and decides nothing.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.memoryGroupLaunchTarget::kernel-export-direct-use::(read as CallableFunction)(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.execTargetBackend::kernel-export-direct-use::(decide as CallableFunction)(ownerPid, target)",
  ),
  // Enumeration of Rust's ledger by scalar group id.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.listMemoryGroups::kernel-export-direct-use::(next as CallableFunction)(after)",
  ),
  // Rust creates a group's backing, issues its resource and says whether the
  // GPU serves the group, each from a scalar group id. The host constructs
  // the Memory Rust asks for through `host_group_memory_create`.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.ensureMemoryGroupBacking::kernel-export-direct-use::(ensure as CallableFunction)(group)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#adoptMemoryGroupStore::kernel-export-direct-use::(read as CallableFunction)(group)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#adoptMemoryGroupStore::kernel-export-direct-use::(servesGpu as CallableFunction)(group)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.prepareMemoryGroupProcess::kernel-export-direct-use::prepare(group, pid, Number(generation & 0xffffffffn), Number(generation >> 32n))",
  ),
  // Rust selects/signals the next member from a scalar group identity and
  // returns a PID or status. The host borrows no memory and only transports
  // the selected native notification.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.stopMemoryGroup::kernel-export-direct-use::stop(group)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.fdSupportsMmapWriteback::kernel-export-direct-use::supports(pid, fd)",
  ),
  // Host file-mapping writeback error: pid, the guest's own mapping
  // address, the file's dev/ino and an fd number. No kernel memory.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.reportHostWritebackError::kernel-export-direct-use::reportError(report.pid ?? 0, BigInt(report.mapAddr ?? 0), backing.dev ?? 0n, backing.ino ?? 0n, report.toldFd ?? -1)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.finalizeExitedProcessBeforeLifecycleNotification::kernel-export-direct-use::getState(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.getForkCount::kernel-export-direct-use::fn(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#processSecureExecWithinKernelEntry::kernel-export-direct-use::query(pid)",
  ),
  // The spawn request's path and blob are caller-address-space values the
  // kernel reads from the caller's memory itself; nothing is staged.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#handleSpawn::kernel-export-direct-use::spawn( parentPid, callerTid, BigInt(pathPtr), Math.min(pathLen, 0xffff_ffff), BigInt(blobPtr), blobLen, )",
  ),
  // An exec request's path and lists are such addresses too.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#handleExec::kernel-export-direct-use::begin( pid, callerTid, dirfd, BigInt(path), BigInt(argv), BigInt(envp), flags, )",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#execRequestOfSpawn::kernel-export-direct-use::find(parentPid, childPid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.execRequestResolve::kernel-export-direct-use::resolve(pid, request, abi)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.execRequestEnd::kernel-export-direct-use::end(pid, request)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.getKernelMemoryPages::kernel-export-direct-use::fn()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.getParentPid::kernel-export-direct-use::getParentPid(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.handleBlockingRetry::kernel-export-direct-use::getAcceptWakeIdx?.(channel.pid, fd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.handleBlockingRetry::kernel-export-direct-use::getFdPipeIdx?.(channel.pid, origArgs[0])",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.handleBlockingRetry::kernel-export-direct-use::getSendPipeIdx?.(channel.pid, origArgs[0])",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.handleExit::kernel-export-direct-use::commitProcessExit(exitStatus)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.handleExit::kernel-export-direct-use::getProcessState(channel.pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.handleFork::kernel-export-direct-use::clearForkChild(childPid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.handleFork::kernel-export-direct-use::kernelForkProcess(parentPid, callerTid, mode)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.handleIpcShmat::kernel-export-direct-use::kernelShmat( channel.pid, callerTid, shmid, // The kernel owns attachment accounting but not the process mapping // address; this legacy ABI slot is intentionally ignored by Rust. 0, flags, )",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.handleIpcShmat::kernel-export-direct-use::recordMapping( channel.pid, callerTid, kernelAllocatedAddr, shmid, size, )",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.inheritHostFdMirrors::kernel-export-direct-use::getAcceptWake?.(parentPid, parentTarget.fd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.execTargetCancel::kernel-export-direct-use::cancel(ownerPid, target)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.execTargetSize::kernel-export-direct-use::size(ownerPid, target)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.kernelExecCommit::kernel-export-direct-use::cancel(pid, target)",
    // Reviewed scalar-only uses: cancel a stale/interrupted caller, and
    // cancel a target whose retained byte length changed. Neither carries
    // a kernel pointer, scratch lease, or reservation authority.
    2,
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.kernelExecCommit::kernel-export-direct-use::commit(pid, callerTid, target)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.kernelExecCommit::kernel-export-direct-use::size(pid, target)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.kernelSpawnExecCommit::kernel-export-direct-use::cancel(childPid, target)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.kernelSpawnExecCommit::kernel-export-direct-use::commit(parentPid, childPid, target)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.kernelSpawnExecCommit::kernel-export-direct-use::size(childPid, target)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.notifyParentOfChildStateTransition::kernel-export-direct-use::hasNoCldStop(parentPid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.pcmClockUpdate::kernel-export-direct-use::clockUpdate(requestedFrames)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#registerProcess::kernel-export-direct-use::getProcessState?.(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.resolveInheritedListenerFd::kernel-export-direct-use::findListenerFd?.(pid, wakeIdx)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.resolveInheritedListenerFd::kernel-export-direct-use::getAcceptWake(pid, fd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.resolveInheritedListenerFd::kernel-export-direct-use::getAcceptWake(pid, preferredFd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.resolvePollReadinessIndices::kernel-export-direct-use::getAcceptWakeIdx(pid, fd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.resolvePollReadinessIndices::kernel-export-direct-use::getRecvPipe(pid, fd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.resumeStoppedProcess::kernel-export-direct-use::getState(pid)",
    6,
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.validateKernelTid::kernel-export-direct-use::validateTask(pid, tid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.audioChannels::kernel-export-direct-use::fn()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.audioPending::kernel-export-direct-use::fn()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.audioSampleRate::kernel-export-direct-use::fn()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.dup3::kernel-export-direct-use::fn(oldfd, newfd, flags)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.fchmod::kernel-export-direct-use::fn(fd, mode)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.fchown::kernel-export-direct-use::fn(fd, uid, gid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.fdatasync::kernel-export-direct-use::fn(fd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.fsync::kernel-export-direct-use::fn(fd)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.ftruncate::kernel-export-direct-use::fn(fd, BigInt(length))",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.getpgrp::kernel-export-direct-use::fn()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.getsid::kernel-export-direct-use::fn(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.setegid::kernel-export-direct-use::fn(egid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.seteuid::kernel-export-direct-use::fn(euid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.setgid::kernel-export-direct-use::fn(gid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.setpgid::kernel-export-direct-use::fn(pid, pgid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.setsid::kernel-export-direct-use::fn()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.setuid::kernel-export-direct-use::fn(uid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.shutdown::kernel-export-direct-use::fn(fd, how)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.signal::kernel-export-direct-use::fn(signum, handler)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.socket::kernel-export-direct-use::fn(domain, type, protocol)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.sysconf::kernel-export-direct-use::fn(name)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel.ts::WasmPosixKernel.umask::kernel-export-direct-use::fn(mask)",
  ),
  // Reviewed: `kernel_rootfs_load_image` takes only the two halves of the
  // image byte length. The kernel pulls the image bytes itself through the
  // `env.host_image_read` provider window installed immediately above the
  // call, so no host-staged kernel-memory borrow crosses this boundary.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-export-direct-use::loadImage(imageLenLo, imageLenHi)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-export-direct-use::loadPersistentImage(imageLenLo, imageLenHi, digest0, digest1, digest2, digest3, digest4, digest5, digest6, digest7, dataCachePages, indexCachePages)",
  ),
  // KIFS v3 accepts eight scalar identity words and obtains volume bytes
  // through the worker's positioned storage provider.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-export-direct-use::mountVolume(...volume.identity)",
  ),
  // Journal control passes only the initialization flag and copied identity
  // words. Mount and handoff move file bytes through the positioned storage
  // imports, which retain custody of the checkpoint and redo handles.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-export-direct-use::mountJournal(initialize, ...words)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.initializeSavedKifsJournal::kernel-export-direct-use::initialize(...words)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.installRootfsImage::kernel-export-direct-use::install(...words)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.rotateKifsJournal::kernel-export-direct-use::prepareCheckpoint(...identityWords)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.rotateKifsJournal::kernel-export-direct-use::prepareLog()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.rotateKifsJournal::kernel-export-direct-use::activate()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.rotateKifsJournal::kernel-export-direct-use::cancel()",
  ),
  // The image export takes a storage slot and a flag. Its bytes cross only the
  // positioned-storage imports.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#writeRootfsImage::kernel-export-direct-use::write(slot, portable ? 1 : 0)",
  ),
  // Generation handoff uses scalar status, identity words and positioned I/O.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.kifsCompactionNeeded::kernel-export-direct-use::needed()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.prepareKifsHandoff::kernel-export-direct-use::prepare(...words)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.activateKifsHandoff::kernel-export-direct-use::activate()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.cancelKifsHandoff::kernel-export-direct-use::cancel()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.stageSavedKifsV3::kernel-export-direct-use::stage(targetSlot, profile, ...words)",
  ),
  // Reviewed: `kernel_set_image_build_determinism` takes the image-build
  // seed and epoch as four 32-bit scalar words, once at boot before any
  // process exists; it borrows no kernel memory.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.init::kernel-export-direct-use::enableDeterminism(seedLo, seedHi, epochLo, epochHi)",
  ),
  // Boot publishes one host CPU count before any guest runs. This export
  // receives a scalar count and borrows no kernel memory.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.init::kernel-export-direct-use::setCpuCount(Math.max(1, Math.min(Math.floor(cpuCount), 0xffff_ffff)) >>> 0)",
  ),
  // `sysinfo` reports the host's memory and load: the kernel host passes
  // two byte counts and three fixed-point load averages as scalars, at boot
  // and before each `sysinfo`. The export borrows no kernel memory.
  reviewedScalarKernelExportCall(
    "host/src/kernel-worker.ts::CentralizedKernelWorker.#reportMachineUsage::kernel-export-direct-use::setUsage( bytes(usage.totalRam), bytes(usage.freeRam), load(usage.loads[0]), load(usage.loads[1]), load(usage.loads[2]), )",
  ),
];

const auditAllowances: AuditAllowance[] = [
  ...nodeNativeSourceMemoryAllowances,
  // In-thread kernel: direct syscalls in process Workers (direct-entry kernels).
  {
    key: "host/src/browser-kernel-worker-entry.ts::handleExec.startAfterCommit::kernel-memory-escape::Object.defineProperty( initialPostFailureData, \"__kandeloTestInitialPostFailure\", { enumerable: true, get: () => { throw new Error(\"injected exec Worker construction failure\"); }, }, )",
    disposition: "kernel-control",
    why: "A test-only copy of the exec start data that throws on structured clone, to inject a Worker construction failure. It carries the same DirectKernelAttachment as the real start data and never reaches a Worker, because its clone fails.",
  },
  {
    key: "host/src/browser-kernel-worker-entry.ts::handlePosixSpawn::kernel-memory-escape::Object.defineProperty(refusedInitData, \"__kandeloTestInitialPostFailure\", { enumerable: true, get: () => { throw new Error(\"injected posix_spawn Worker start failure\"); }, })",
    disposition: "kernel-control",
    why: "A test-only copy of the posix_spawn start data that throws on structured clone, to inject a Worker start failure. It carries the same DirectKernelAttachment as the real start data and never reaches a Worker, because its clone fails.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::attachDirectKernel::wasm-instance-authority::new WebAssembly.Instance(trampoline(), { h: { first } })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The syscall trampoline (trampoline.wat) defines no memory and imports only the first-call JavaScript entry. Its one-slot table later holds the attached kernel's kernel_direct_syscall export; only the syscall submit module imports its call export, as its direct entry, and the guest program calls that module.",
  },
  {
    key: "host/src/syscall-submit.ts::syscallSubmitFunction::wasm-instance-authority::new WebAssembly.Instance(module, { env: { memory }, [SYSCALL_SUBMIT_HOST_MODULE]: hostImports, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The syscall submit module (crates/syscall-submit) imports only the program's own memory and two host functions: the heap safepoint and this Worker's in-thread kernel entry (or a fallback that sends every call to the channel). It is never given kernel memory, and its build check forbids data, tables, globals and a start function, so it owns no state in program memory.",
  },
  {
    key: "host/src/fork-resume-generator.ts::GeneratorInstance.constructor::wasm-memory-authority::new WebAssembly.Memory({ initial: WPK_FORK_RESUME_MODULE_INITIAL_PAGES, maximum, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The fork resume generator's own memory: unshared, private to the kernel's one generator Worker and bounded by WPK_FORK_RESUME_MODULE_MAX_PAGES and the resume maps of the programs it holds. Only the generator instance below imports it; the generator Worker copies the resume maps and requested ranges of program bytes in and the generated module bytes out. No kernel or program memory is involved.",
  },
  {
    key: "host/src/fork-resume-generator.ts::GeneratorInstance.constructor::wasm-instance-authority::new WebAssembly.Instance(module, { [WPK_FORK_RESUME_MODULE_MEMORY_MODULE]: { [WPK_FORK_RESUME_MODULE_MEMORY_NAME]: this.memory, [WPK_FORK_RESUME_MODULE_IMPORT_READ]: read, }, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The fork resume generator (crates/fork-resume, embedded in the kernel) imports only its private memory above and the program reader; the kernel build check forbids any other import. The reader copies ranges of an indexed program's immutable bytes (a main program's or a loaded side module's, sent to the generator Worker as a copy and never program memory) into the generator's memory. The generator writes generated code there and never sees kernel or program memory.",
  },
  {
    key: "host/src/fork-on-demand-resume.ts::resolveContinuationSites::wasm-instance-authority::new WebAssembly.Instance(module, imports)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "Generated resume code for the main program's own saved call sites. It imports only entities that program exports (its memory, globals, tables, tags and function catalog) and the first new slot of the program's site table. On JavaScriptCore it also imports this thread's channel address and the process memory for its retirement checks. Imports from any other module are refused before instantiation, so it receives exactly the program's own memory, never kernel memory.",
  },
  {
    key: "host/src/retirement-checks.ts::RetirementChecksRewriter.#start::wasm-memory-authority::new WebAssembly.Memory({ initial: RETIREMENT_CHECKS_INITIAL_PAGES, maximum: maximumPages, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The retirement checks rewriter's own memory: unshared, private to the one rewriter object that creates it and bounded by RETIREMENT_CHECKS_MAX_PAGES and the size of the program being rewritten. Only the rewriter instance below imports it; requested ranges of program bytes are copied in and the rewritten module's bytes out. No kernel or program memory is involved.",
  },
  {
    key: "host/src/retirement-checks.ts::RetirementChecksRewriter.#start::wasm-instance-authority::new WebAssembly.Instance(this.#module, { env: { memory, rc_read: (offset: number, length: number, destination: number): number => { offset >>>= 0; length >>>= 0; if (offset + length > this.#input.byteLength) return 1; new Uint8Array(memory.buffer, destination >>> 0, length) .set(this.#input.subarray(offset, offset + length)); return 0; }, rc_write: (source: number, length: number): number => { length >>>= 0; if (this.#written + length > this.#output.byteLength) return 1; this.#output.set(new Uint8Array(memory.buffer, source >>> 0, length), this.#written); this.#written += length; return 0; }, }, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The retirement checks rewriter (crates/retirement-checks, embedded in the kernel) imports only its private memory above and two functions over the program's immutable module bytes and the rewritten copy; the kernel build check forbids any other import. It never sees kernel or program memory.",
  },
  {
    key: "host/src/fork-on-demand-resume.ts::prepareOnDemandResume::wasm-instance-authority::new WebAssembly.Instance(module, imports)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "Generated resume code is a continuation of the programs' own functions: from each program on the stack (the main program and any loaded on-demand side module) under program.<k>, it imports only entities that program exports (its memory, globals, tables, tags and function catalog), plus this Worker's cursors, depth and leaf under resume, and on JavaScriptCore this thread's channel address and the process memory for its retirement checks. Imports from any other module are refused before instantiation, so it receives exactly the programs' own memory, never kernel memory.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateGuestBridge::kernel-memory-escape::new WebAssembly.Instance(bridge32(), { k: { memory }, p: { memory: guest }, b: { pid: immutable(\"i32\", pid) }, })",
    disposition: "kernel-control",
    why: "The bridge module (bridge32.wat) imports the kernel Memory and this Worker's one wasm32 process Memory and exports only the kernel's host_proc_read_bytes/write_bytes/validate_range imports, each bounds-checked in Wasm against that pid. Its exports go only into the procslots table of this Worker's kernel instance.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateGuestBridge::kernel-memory-escape::new WebAssembly.Instance(groupBridge32(), { k: { memory }, g: { memory: guest.memory }, a: { live: guest.access.live, check: guest.access.check, span: guest.access.span }, b: { pid: immutable(\"i32\", pid), root: immutable(\"i32\", guest.root), maximum: immutable(\"i32\", guest.maximumPages), replica: immutable(\"i32\", guest.replica), serial: immutable(\"i64\", guest.serial), generation: immutable(\"i64\", guest.generation), }, })",
    disposition: "kernel-control",
    why: "The grouped bridge (groupbridge32.wat) imports the kernel Memory, this Worker's group Memory and the SDK access module's live, check and span exports, and exports only the kernel's host_proc_read_bytes/write_bytes/validate_range imports. Each proves the pid, the running image, the kernel range and every guest page's rights in Wasm before it copies, and answers EFAULT otherwise. Its exports go only into the procslots table of this Worker's kernel instance.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateGuestBridge::wasm-instance-authority::new WebAssembly.Instance(bridge32(), { k: { memory }, p: { memory: guest }, b: { pid: immutable(\"i32\", pid) }, })",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "The bridge module (bridge32.wat) imports the kernel Memory and this Worker's one wasm32 process Memory and exports only the kernel's host_proc_read_bytes/write_bytes/validate_range imports, each bounds-checked in Wasm against that pid. Its exports go only into the procslots table of this Worker's kernel instance.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateGuestBridge::wasm-instance-authority::new WebAssembly.Instance(groupBridge32(), { k: { memory }, g: { memory: guest.memory }, a: { live: guest.access.live, check: guest.access.check, span: guest.access.span }, b: { pid: immutable(\"i32\", pid), root: immutable(\"i32\", guest.root), maximum: immutable(\"i32\", guest.maximumPages), replica: immutable(\"i32\", guest.replica), serial: immutable(\"i64\", guest.serial), generation: immutable(\"i64\", guest.generation), }, })",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "The grouped bridge (groupbridge32.wat) imports the kernel Memory, this Worker's group Memory and the SDK access module's live, check and span exports, and exports only the kernel's host_proc_read_bytes/write_bytes/validate_range imports. Each proves the pid, the running image, the kernel range and every guest page's rights in Wasm before it copies, and answers EFAULT otherwise. Its exports go only into the procslots table of this Worker's kernel instance.",
  },
  {
    key: "host/src/syscall-submit.ts::groupedSubmit::wasm-instance-authority::new WebAssembly.Instance(groupSubmitModule(), { a: { load: access.load }, h: binding.guardHostFunctions({ channel: overChannel, exited }), b: { root: i32(root), maximum: i32(maximumPages), replica: i32(replica) }, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The grouped submit module (groupsubmit.wat) defines no memory and imports none, only the SDK access module's translated load, two host functions over the group address space and three constants of this image. Its tables hold the program's own checkpoint and this Worker's in-thread kernel entry, and only its submit export reaches the program.",
  },
  {
    key: "host/src/grouped-worker-initialization.ts::own::kernel-memory-escape::Object.getPrototypeOf(value)",
    disposition: "kernel-control",
    why: "Validates a grouped launch's start data as a plain record and copies its own data fields. When that data carries a DirectKernelAttachment, this reads only the record's prototype and property descriptors, never the kernel Memory or its contents, and the attachment goes unchanged into the Worker's LAUNCH message, as an ordinary process Worker's start data carries it.",
  },
  {
    key: "host/src/grouped-worker-initialization.ts::own::kernel-memory-escape::Object.getOwnPropertyDescriptors(value)",
    disposition: "kernel-control",
    why: "Validates a grouped launch's start data as a plain record and copies its own data fields. When that data carries a DirectKernelAttachment, this reads only the record's prototype and property descriptors, never the kernel Memory or its contents, and the attachment goes unchanged into the Worker's LAUNCH message, as an ordinary process Worker's start data carries it.",
  },
  {
    key: "host/src/grouped-worker-initialization.ts::own::kernel-memory-escape::Object.getOwnPropertySymbols(value)",
    disposition: "kernel-control",
    why: "Validates a grouped launch's start data as a plain record and copies its own data fields. When that data carries a DirectKernelAttachment, this reads only the record's prototype and property descriptors, never the kernel Memory or its contents, and the attachment goes unchanged into the Worker's LAUNCH message, as an ordinary process Worker's start data carries it.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.directAttachmentForGroupedTask::kernel-memory-return::this.directAttachment(pid, tid, registration.memory)",
    disposition: "kernel-control",
    why: "Only when direct syscalls are enabled and pid is a registered grouped process: the attachment for that grouped Worker's launch, from directAttachment, which carries the shared kernel Memory for the Worker's own kernel instance.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateKernel::kernel-memory-escape::new WebAssembly.Instance(module, { env: envImports })",
    disposition: "kernel-control",
    why: "This Worker's own kernel instance on the shared kernel Memory, the in-thread kernel's core. Its exports stay in this module: only the syscall submit module reaches kernel_direct_syscall, through the trampoline, and kernel policy runs in Rust under the kernel lock.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateKernel::kernel-memory-store::envImports[imp.name] = memory",
    disposition: "kernel-control",
    why: "The kernel module's own memory import is satisfied with the shared kernel Memory; envImports goes only to that kernel instantiation.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateAndAttach::kernel-view-escape::Atomics.compareExchange(words, lock, 0, 1)",
    disposition: "kernel-control",
    why: "The boot-area lock word: its address comes from the kernel's KANDELO_DIRECT_BOOT export and is range- and alignment-checked first. The Worker takes and releases this one word to use the boot stack while attaching; the view is local to the attach.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateAndAttach::kernel-view-escape::Atomics.store(words, lock, 0)",
    disposition: "kernel-control",
    why: "The boot-area lock word: its address comes from the kernel's KANDELO_DIRECT_BOOT export and is range- and alignment-checked first. The Worker takes and releases this one word to use the boot stack while attaching; the view is local to the attach.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateKernel::kernel-view::new DataView(memory.buffer)",
    disposition: "rust-lent",
    why: "host_clock_gettime writes the two 8-byte destinations Rust lent through the import, after proving both lie in the current kernel buffer (EFAULT otherwise, never a throw under the kernel lock). The view is local to the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateAndAttach::kernel-view::new Int32Array(memory.buffer)",
    disposition: "kernel-control",
    why: "The boot-area lock word: its address comes from the kernel's KANDELO_DIRECT_BOOT export and is range- and alignment-checked first. The Worker takes and releases this one word to use the boot stack while attaching; the view is local to the attach.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateKernel::kernel-view::new Uint8Array(memory.buffer, start, count)",
    disposition: "rust-lent",
    why: "host_getrandom publishes at most 64 KiB of already generated bytes into the destination Rust lent, after a range proof against the current kernel buffer, as the kernel Worker's import does. The view is local to the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateAndAttach::kernel-write::Atomics.compareExchange(words, lock, 0, 1)",
    disposition: "kernel-control",
    why: "The boot-area lock word: its address comes from the kernel's KANDELO_DIRECT_BOOT export and is range- and alignment-checked first. The Worker takes and releases this one word to use the boot stack while attaching; the view is local to the attach.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateAndAttach::kernel-write::Atomics.store(words, lock, 0)",
    disposition: "kernel-control",
    why: "The boot-area lock word: its address comes from the kernel's KANDELO_DIRECT_BOOT export and is range- and alignment-checked first. The Worker takes and releases this one word to use the boot stack while attaching; the view is local to the attach.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateKernel::kernel-write::new Uint8Array(memory.buffer, start, count).set(bytes)",
    disposition: "rust-lent",
    why: "host_getrandom publishes at most 64 KiB of already generated bytes into the destination Rust lent, after a range proof against the current kernel buffer, as the kernel Worker's import does. The view is local to the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateKernel::kernel-write::view.setBigInt64(nsec, ns % 1_000_000_000n, true)",
    disposition: "rust-lent",
    why: "host_clock_gettime writes the two 8-byte destinations Rust lent through the import, after proving both lie in the current kernel buffer (EFAULT otherwise, never a throw under the kernel lock). The view is local to the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateKernel::kernel-write::view.setBigInt64(sec, ns / 1_000_000_000n, true)",
    disposition: "rust-lent",
    why: "host_clock_gettime writes the two 8-byte destinations Rust lent through the import, after proving both lie in the current kernel buffer (EFAULT otherwise, never a throw under the kernel lock). The view is local to the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateKernel::wasm-instance-authority::new WebAssembly.Instance(module, { env: envImports })",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "This Worker's own kernel instance on the shared kernel Memory, the in-thread kernel's core. Its exports stay in this module: only the syscall submit module reaches kernel_direct_syscall, through the trampoline, and kernel policy runs in Rust under the kernel lock.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#armDirectDoorbell.listen::kernel-view-escape::Atomics.waitAsync(words, index, seen)",
    disposition: "kernel-read",
    why: "The direct-syscall doorbell word reported by kernel_direct_doorbell_addr, range- and alignment-checked against the kernel buffer. The kernel Worker only loads and waits on it (Atomics.load, Atomics.waitAsync) and never writes; a static address stays valid when the memory grows.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#armDirectDoorbell::kernel-view::new Int32Array(this.#kernelMemory.buffer)",
    disposition: "kernel-read",
    why: "The direct-syscall doorbell word reported by kernel_direct_doorbell_addr, range- and alignment-checked against the kernel buffer. The kernel Worker only loads and waits on it (Atomics.load, Atomics.waitAsync) and never writes; a static address stays valid when the memory grows.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.directPreparation::kernel-memory-return::memory",
    disposition: "kernel-control",
    why: "Only when direct syscalls are enabled, the preparation carries the shared kernel Memory for a Worker's own kernel instance, to a spare Worker or inside a process Worker's attachment (DirectKernelPreparation.memory is seeded as kernel memory, so its uses there are audited).",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.directPreparation::kernel-memory-escape::directKernelIds.get(memory)",
    disposition: "kernel-control",
    why: "The kernel Memory is only a WeakMap key: its identity names the kernel generation (kernelId) so a Worker never attaches an instance it prepared on another kernel memory. Nothing reads or writes the memory there.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.directPreparation::kernel-memory-escape::directKernelIds.set(memory, kernelId = ++lastDirectKernelId)",
    disposition: "kernel-control",
    why: "The kernel Memory is only a WeakMap key: its identity names the kernel generation (kernelId) so a Worker never attaches an instance it prepared on another kernel memory. Nothing reads or writes the memory there.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.directAttachment::kernel-memory-return::preparation",
    disposition: "kernel-control",
    why: "Only when direct syscalls are enabled, the attachment returned for a process Worker's start data extends the preparation, which carries the shared kernel Memory for that Worker's own kernel instance (DirectKernelPreparation.memory is seeded as kernel memory, so its uses there are audited).",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::preparedKernelMemory::kernel-memory-return::return preparation?.memory;",
    disposition: "kernel-control",
    why: "Returns the kernel Memory this Worker's own direct-kernel preparation already holds, for the Worker entry's drain only. On JavaScriptCore only (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround), a process Worker's drain, once its activation ends, keeps its own kernel Memory referenced until every instance it retained is collected, so the instances unregister from a live memory. drainRetainedInstances holds the reference and clones its buffer to drive a collection (see the structuredClone allowance); nothing reads, writes or posts the memory there.",
  },
  {
    key: "host/src/worker-entry-browser.ts::<module>::kernel-memory-return::init.direct?.memory",
    disposition: "kernel-control",
    count: 2,
    why: "The process and thread init paths name the attachment's kernel Memory for the drain they pass to the terminal fence. On JavaScriptCore only (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround), a process Worker's drain, once its activation ends, keeps its own kernel Memory referenced until every instance it retained is collected, so the instances unregister from a live memory. drainRetainedInstances holds the reference and clones its buffer to drive a collection (see the structuredClone allowance); nothing reads, writes or posts the memory there.",
  },
  {
    key: "host/src/worker-entry-browser.ts::<module>::kernel-memory-return::preparedKernelMemory()",
    disposition: "kernel-control",
    why: "A stopped spare names its prepared kernel Memory for the drain its terminal fence runs. On JavaScriptCore only (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround), a process Worker's drain, once its activation ends, keeps its own kernel Memory referenced until every instance it retained is collected, so the instances unregister from a live memory. drainRetainedInstances holds the reference and clones its buffer to drive a collection (see the structuredClone allowance); nothing reads, writes or posts the memory there.",
  },
  {
    key: "host/src/worker-entry-browser.ts::drainFor::kernel-memory-escape::memories().filter((m): m is WebAssembly.Memory => m !== undefined)",
    disposition: "kernel-control",
    why: "On JavaScriptCore only (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround), a process Worker's drain, once its activation ends, keeps its own kernel Memory referenced until every instance it retained is collected, so the instances unregister from a live memory. drainRetainedInstances holds the reference and clones its buffer to drive a collection (see the structuredClone allowance); nothing reads, writes or posts the memory there.",
  },
  {
    key: "host/src/wasm-instance-retention.ts::noteKernelMemoryInstance::kernel-memory-escape::retainedKernelMemories.add(memory)",
    disposition: "kernel-control",
    why: "On JavaScriptCore only (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround), a process Worker records the exact kernel Memory object each of its kernel instances imports, in a module-level set that the drain empties when every instance is collected. The set only keeps the object alive, so an instance never outlives the Memory object a grow reads through it; nothing reads, writes or posts the memory there.",
  },
  {
    key: "host/src/wasm-instance-retention.ts::drainRetainedInstances::kernel-buffer-escape::structuredClone(memory.buffer)",
    disposition: "kernel-control",
    why: "On JavaScriptCore only (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround), the drain clones the buffer of each Memory the Worker already holds, the kernel Memory among them, and drops the clone at once: the engine charges each new wrapper of a shared buffer with its whole length, which prompts the full collection that collects the retained instances. The clone wraps the same bytes and stays in the Worker; nothing reads, writes, keeps or posts it.",
  },
  {
    key: "host/src/node-kernel-worker-entry.ts::handleInit::kernel-memory-return::kernelWorker?.directPreparation()",
    disposition: "kernel-control",
    why: "The Node adapter's spare-preparation provider: with direct syscalls enabled, it returns the shared kernel Memory and kernel Module, for a spare Worker to instantiate its own kernel instance before a launch takes it. The adapter only transports it by structured clone; in the Worker only prepareDirectKernel reads it, and the guest program receives the syscall trampoline, never the Memory (worker-entry.ts, worker-entry-browser.ts).",
  },
  {
    key: "host/src/browser-kernel-worker-entry.ts::handleInit::kernel-memory-return::kernelWorker?.directPreparation()",
    disposition: "kernel-control",
    why: "The browser adapter's spare-preparation provider: with direct syscalls enabled, it returns the shared kernel Memory and kernel Module, for a spare Worker to instantiate its own kernel instance before a launch takes it. The adapter only transports it by structured clone; in the Worker only prepareDirectKernel reads it, and the guest program receives the syscall trampoline, never the Memory (worker-entry.ts, worker-entry-browser.ts).",
  },
  {
    key: "host/src/spare-worker-pool.ts::postSparePreparation::kernel-memory-escape::worker.postMessage(message)",
    disposition: "kernel-control",
    why: "Posts a new spare Worker its DirectPrepareMessage: the shared kernel Memory and kernel Module, for a spare Worker to instantiate its own kernel instance before a launch takes it. The adapter only transports it by structured clone; in the Worker only prepareDirectKernel reads it, and the guest program receives the syscall trampoline, never the Memory (worker-entry.ts, worker-entry-browser.ts).",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::prepareDirectKernel::kernel-memory-store::preparation = next",
    disposition: "kernel-control",
    why: "The Worker keeps the kernel Worker's preparation (kernel Memory, Module and import list) only to instantiate its own kernel instance, now and again after a process when the realm is reused. Nothing else reads it.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateKernel::wasm-instance-authority::new WebAssembly.Instance(procSlots())",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "procslots.wat defines no memory and imports nothing. Its exports are the kernel instance's host_proc_read_bytes/write_bytes/validate_range imports, forwarding through a three-slot table that attach fills with this process's bridge32 exports; they go only to the kernel instance.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/offsets-node.mjs::<module>::wasm-memory-authority::new WebAssembly.Memory({initial:64,maximum:128,shared:true})",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "Standalone translator offset oracle owns at most128pages of independent test memory in a disposable Node Worker. No Rust kernel or persistent browser/audio realm receives its storage; only copied check names leave the Worker.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/offsets-node.mjs::<module>::wasm-instance-authority::WebAssembly.instantiate(await readFile(workerData),{[G.MEMORY_GROUP_MODULE]:{memory},[G.MEMORY_GROUP_GROWTH_MODULE]:{[G.MEMORY_GROUP_GROWTH_IMPORT]:()=>{throw Error('Unexpected kernel growth in offset fixture');}}})",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The independent offset/split/atomic/overflow oracle instantiates only its translated fixture in its own bounded Worker-local test memory. Instance exports and views remain in that disposable Worker; no kernel memory participates.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/fast-path-node.mjs::<module>::wasm-memory-authority::new WebAssembly.Memory({ initial: 64, maximum: 128, shared: true })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The translator's inline single-page path oracle owns at most 128 pages of independent test memory in a disposable Node Worker. No Rust kernel or persistent browser/audio realm receives its storage; only copied check names leave the Worker.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/fast-path-node.mjs::<module>::wasm-instance-authority::WebAssembly.instantiate(await readFile(workerData), { [G.MEMORY_GROUP_MODULE]: { memory }, [G.MEMORY_GROUP_GROWTH_MODULE]: { [G.MEMORY_GROUP_GROWTH_IMPORT]: () => { throw Error('Unexpected kernel growth in fast-path fixture'); } } })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The inline single-page path oracle instantiates only its translated fixture in its own bounded Worker-local test memory. Instance exports and views remain in that disposable Worker; no kernel memory participates.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/bench-runner.mjs::ordinary::wasm-memory-authority::new WebAssembly.Memory({ initial: pages, maximum: pages, shared: true })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The translator micro-benchmark's ordinary build owns its own fixed-size test memory in a disposable Worker (Node or browser). No Rust kernel or persistent realm receives it; only copied timings and checksums leave the Worker.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/bench-runner.mjs::ordinary::wasm-instance-authority::WebAssembly.instantiate(bytes, { env: { memory } })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The micro-benchmark instantiates only its ordinary fixture against that Worker-local memory; exports stay in the disposable Worker and no kernel memory participates.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/bench-runner.mjs::grouped::wasm-memory-authority::new WebAssembly.Memory({ initial: FRAME0 + pages, maximum: FRAME0 + pages, shared: true })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The micro-benchmark's translated build owns a fixed protocol address space (root, scratch, replica and frames) in its own test memory in a disposable Worker. No Rust kernel or persistent realm receives it; only copied timings and checksums leave the Worker.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/bench-runner.mjs::grouped::wasm-instance-authority::WebAssembly.instantiate(bytes, imports)",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The micro-benchmark instantiates only its translated fixture against that Worker-local memory and a growth import that throws; exports stay in the disposable Worker and no kernel memory participates.",
  },
  {
    key: "host/src/kgpu/gpu-worker.ts::startGpuWorker::wasm-memory-authority::new WebAssembly.Memory({ initial: GPU_EXECUTOR_INITIAL_PAGES, maximum: GPU_EXECUTOR_MAX_PAGES })",
    disposition: "non-kernel",
    authorityOwner: "framebuffer",
    why: "The disposable GPU worker allocates the kgpu executor's private nonshared memory, device-side state like the GBM baseline. It runs in its own worker, apart from any kernel Memory, and its 16 MiB ceiling is budgeted in runtime-memory-profile.ts.",
  },
  {
    key: "host/src/kgpu/gpu-worker.ts::startGpuWorker::wasm-instance-authority::WebAssembly.instantiate(bytes, { env: { memory }, kgpu_backend: shell.imports() })",
    disposition: "non-kernel",
    authorityOwner: "framebuffer",
    why: "The kgpu executor instance imports only its own private memory and the backend callbacks. Group memory reaches it only as bytes the shell copies into that memory, and no kernel Memory exists in the GPU worker.",
  },
  {
    key: "host/src/kgpu/gpu-worker.ts::startGpuReplay::wasm-memory-authority::new WebAssembly.Memory({ initial: GPU_EXECUTOR_INITIAL_PAGES, maximum: GPU_EXECUTOR_MAX_PAGES })",
    disposition: "non-kernel",
    authorityOwner: "framebuffer",
    why: "A regression replay (test-only, slice 7 J8) runs a fresh kgpu executor in its own disposable GPU worker with no kernel. Its private nonshared memory has the live executor's 16 MiB ceiling (runtime-memory-profile.ts); no kernel or group Memory exists in that worker.",
  },
  {
    key: "host/src/kgpu/gpu-worker.ts::startGpuReplay::wasm-instance-authority::WebAssembly.instantiate(bytes, { env: { memory }, kgpu_backend: shell.imports() })",
    disposition: "non-kernel",
    authorityOwner: "framebuffer",
    why: "The replay executor instance imports only its own private memory and the backend callbacks, as the live worker's does. Captured group bytes reach it only as copies the shell makes from the replay backing; the instance is dropped with the disposable worker.",
  },
  {
    key: "host/src/kgpu/gpu-worker.ts::startGpuReplay::wasm-memory-authority::new WebAssembly.Memory({ initial: 0, maximum: 0 })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "A replay has no memory group: this zero-page nonshared memory fills the init's groupMemory slot so the shell's shape is the live one. It holds no bytes and cannot grow; reads go to the replay backing instead.",
  },
  {
    key: "host/src/kgpu/replay-capture.ts::<module>::wasm-memory-authority::new WebAssembly.Memory({ initial: 0, maximum: 0 })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "A ReplayBacking starts as a zero-page nonshared memory until the replay's header sizes it. It holds no bytes and cannot grow.",
  },
  {
    key: "host/src/kgpu/replay-capture.ts::ReplayBacking.resize::wasm-memory-authority::new WebAssembly.Memory({ initial: pages, maximum: pages })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The replay's stand-in for a group backing: a fresh nonshared memory in the disposable replay worker, sized exactly to the replay header's backing (no growth reservation) and refused above a memory group's maximum pages, so it never exceeds the backing it replaces. Only the replay's own captured bytes are poked into it; no guest, kernel or persistent realm shares it.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/runner.mjs::check::wasm-instance-authority::WebAssembly.instantiate(bytes,memoryImports(memory))",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    count: 2,
    why: "The independent copy oracle and thread-attach fixture import only disposable Worker-owned test memory and a growth callback that throws if used. No Rust kernel or persistent page/audio realm receives this storage.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/runner.mjs::check::wasm-instance-authority::WebAssembly.instantiate(bytes,memoryImports(memory, delta => { growthRequests.push(delta >>> 0); return growthResult; }))",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The standalone translator fixture imports its bounded Worker-owned test memory. Its growth callback records a scalar delta and returns a chosen scalar result; it neither allocates frames nor publishes mappings. Actual allocation is tested against the Rust kernel separately.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/runner.mjs::check::wasm-instance-authority::WebAssembly.instantiate(bytes,{[G.MEMORY_GROUP_MODULE]:{memory}})",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "Negative translator fixture omits the required growth import and requires instantiation refusal. Only disposable Worker-owned synthetic memory is supplied; no accepted instance or Rust kernel memory escapes.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/runner.mjs::check::wasm-instance-authority::WebAssembly.instantiate(bytes,{env:{memory}})",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "Negative translator fixture deliberately attempts the ordinary env.memory import and requires instantiation refusal. No instance is admitted and no Rust kernel memory participates.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/runner.mjs::check::wasm-memory-authority::new WebAssembly.Memory({initial:64,maximum:128,shared:true})",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    count: 2,
    why: "The independent large-copy oracle and primary compiled-C fixture each own a separate bounded shared test memory of at most128pages inside a disposable Worker. Only copied check metadata leaves that realm; neither allocation is Rust kernel memory.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/data-init-runner.mjs::checkDataInit::wasm-memory-authority::new WebAssembly.Memory({initial:3,maximum:32,shared:true})",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The native Wasm initialization oracle owns this bounded ordinary test memory inside a disposable Worker. It is independent of grouped storage and Rust kernel memory; only copied check names are returned.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/data-init-runner.mjs::checkDataInit::wasm-memory-authority::new WebAssembly.Memory({initial:64,maximum:128,shared:true})",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The translated initialization fixture owns this bounded shared test backing inside a disposable Worker. No kernel, persistent page or audio realm receives the memory or its views; the result contains only copied check metadata.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/data-init-runner.mjs::checkDataInit::wasm-instance-authority::WebAssembly.instantiate(ordinaryBytes,{env:{memory:plainMemory}})",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The native initialization oracle imports only its Worker-local ordinary test memory. Its exports remain local to synchronous comparisons against the translated fixture; no Rust kernel participates.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/data-init-runner.mjs::checkDataInit::wasm-instance-authority::WebAssembly.instantiate(groupedBytes,memoryImports(memory))",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The translated initialization fixture imports only its independent Worker-owned group backing. Its exports and views remain in that disposable realm; only copied check names leave it.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/data-init-runner.mjs::checkDataInit::wasm-instance-authority::WebAssembly.instantiate(activeOrdinaryBytes,{env:{memory:plainMemory}})",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The active-data native oracle reuses its Worker-local ordinary memory and requires the original start function to trap. No accepted instance, export or kernel memory escapes this negative control.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/data-init-runner.mjs::checkDataInit::wasm-instance-authority::WebAssembly.instantiate(activeGroupedBytes,memoryImports(memory))",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The active-data translated oracle reuses its Worker-owned group backing to test data-drop/start ordering. The instance and exports stay local and only copied result metadata is returned; no Rust kernel participates.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::exitWhileHoldingLock::kernel-export-direct-use::(kernel.kernel_direct_bkl_addr as () => number)()",
    disposition: "kernel-control",
    why: "Test-only fault boundary (KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK=1 on Node, host/test/worker-supervisor-dead-holder.test.ts): inside a direct clock_gettime, with the kernel lock held, it reads the lock word's address (kernel_direct_bkl_addr, ()->i32) and only reads and waits on that one word until the kernel Worker sleeps on it, then ends the Worker. It writes no kernel memory and lends no range or scratch.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::exitWhileHoldingLock::kernel-view::new Int32Array(memory.buffer, (kernel.kernel_direct_bkl_addr as () => number)(), 1)",
    disposition: "kernel-read",
    why: "Test-only fault boundary (KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK=1 on Node, host/test/worker-supervisor-dead-holder.test.ts): inside a direct clock_gettime, with the kernel lock held, it reads the lock word's address (kernel_direct_bkl_addr, ()->i32) and only reads and waits on that one word until the kernel Worker sleeps on it, then ends the Worker. It writes no kernel memory and lends no range or scratch.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateKernel::kernel-pointer-export-bypass::exitWhileHoldingLock(testInstance.exports as Record<string, unknown>, memory)",
    disposition: "kernel-control",
    why: "Test-only fault boundary (KANDELO_TEST_DIRECT_EXIT_HOLDING_LOCK=1 on Node, host/test/worker-supervisor-dead-holder.test.ts): inside a direct clock_gettime, with the kernel lock held, it reads the lock word's address (kernel_direct_bkl_addr, ()->i32) and only reads and waits on that one word until the kernel Worker sleeps on it, then ends the Worker. It writes no kernel memory and lends no range or scratch.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::kernel-memory-escape::new WebAssembly.Instance(module, { env })",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory only to wait (Atomics.waitAsync) on the one lock word whose aligned, range-checked index kernel_direct_bkl_addr reported; it never writes kernel memory from JavaScript, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::kernel-memory-store::env[imp.name] = memory",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory only to wait (Atomics.waitAsync) on the one lock word whose aligned, range-checked index kernel_direct_bkl_addr reported; it never writes kernel memory from JavaScript, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::kernel-memory-store::this.#memory = memory",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory only to wait (Atomics.waitAsync) on the one lock word whose aligned, range-checked index kernel_direct_bkl_addr reported; it never writes kernel memory from JavaScript, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::wasm-instance-authority::new WebAssembly.Instance(module, { env })",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory only to wait (Atomics.waitAsync) on the one lock word whose aligned, range-checked index kernel_direct_bkl_addr reported; it never writes kernel memory from JavaScript, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.waitUntilNotHeldBy::kernel-view-escape::Atomics.waitAsync(word, this.#lockIndex, expected)",
    disposition: "kernel-read",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory only to wait (Atomics.waitAsync) on the one lock word whose aligned, range-checked index kernel_direct_bkl_addr reported; it never writes kernel memory from JavaScript, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.waitUntilNotHeldBy::kernel-view::new Int32Array(this.#memory.buffer)",
    disposition: "kernel-read",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory only to wait (Atomics.waitAsync) on the one lock word whose aligned, range-checked index kernel_direct_bkl_addr reported; it never writes kernel memory from JavaScript, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.#directLockEntryFailure::kernel-export-direct-use::this.#directLockHolder?.()",
    disposition: "kernel-control",
    why: "kernel_direct_lock_holder is ()->i32, called after taking the kernel lock trapped: it reads the poisoned lock word and returns the dead holder's owner id, which only names the process in the failure message. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateOnKernelMemory.livePages::kernel-memory-escape::memory.grow(0)",
    disposition: "kernel-control",
    why: "Reads the kernel memory's true size under the engine's lock, before and after an instantiation on it. Growing by zero pages changes nothing; the size only decides whether the instance is created again (the JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE workaround on Bun).",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateOnKernelMemory.livePages::kernel-memory-return::(): number => memory.grow(0)",
    disposition: "kernel-control",
    why: "Reads the kernel memory's true size under the engine's lock, before and after an instantiation on it. Growing by zero pages changes nothing; the size only decides whether the instance is created again (the JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE workaround on Bun).",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateOnKernelMemory::kernel-view::new Int32Array(memory.buffer, growGate, 1)",
    disposition: "kernel-control",
    why: "The kernel-memory grow gate: one i32 whose address comes from the kernel's kernel_memory_grow_gate_addr export; the Int32Array constructor rejects an out-of-range or misaligned address before any access. On JavaScriptCore an instantiation on kernel memory counts itself in and out of this word so the kernel never grows the memory while an instance is being created (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround); the view is local to the instantiation.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateOnKernelMemory::kernel-view-escape::Atomics.compareExchange(word, 0, state, state + 1)",
    disposition: "kernel-control",
    why: "The kernel-memory grow gate: one i32 whose address comes from the kernel's kernel_memory_grow_gate_addr export; the Int32Array constructor rejects an out-of-range or misaligned address before any access. On JavaScriptCore an instantiation on kernel memory counts itself in and out of this word so the kernel never grows the memory while an instance is being created (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround); the view is local to the instantiation.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateOnKernelMemory::kernel-view-escape::Atomics.sub(word, 0, 1)",
    disposition: "kernel-control",
    why: "The kernel-memory grow gate: one i32 whose address comes from the kernel's kernel_memory_grow_gate_addr export; the Int32Array constructor rejects an out-of-range or misaligned address before any access. On JavaScriptCore an instantiation on kernel memory counts itself in and out of this word so the kernel never grows the memory while an instance is being created (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround); the view is local to the instantiation.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateOnKernelMemory::kernel-write::Atomics.compareExchange(word, 0, state, state + 1)",
    disposition: "kernel-control",
    why: "The kernel-memory grow gate: one i32 whose address comes from the kernel's kernel_memory_grow_gate_addr export; the Int32Array constructor rejects an out-of-range or misaligned address before any access. On JavaScriptCore an instantiation on kernel memory counts itself in and out of this word so the kernel never grows the memory while an instance is being created (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround); the view is local to the instantiation.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateOnKernelMemory::kernel-write::Atomics.sub(word, 0, 1)",
    disposition: "kernel-control",
    why: "The kernel-memory grow gate: one i32 whose address comes from the kernel's kernel_memory_grow_gate_addr export; the Int32Array constructor rejects an out-of-range or misaligned address before any access. On JavaScriptCore an instantiation on kernel memory counts itself in and out of this word so the kernel never grows the memory while an instance is being created (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround); the view is local to the instantiation.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.init::kernel-export-direct-use::(growGate as () => number | bigint)()",
    disposition: "kernel-control",
    why: "kernel_memory_grow_gate_addr is ()->i32/i64: it returns the address of the kernel-memory grow gate word, kept as a number for process Workers' kernel instantiations. No pointer or scratch authority crosses into the kernel.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.constructor::kernel-memory-escape::intrinsicApply( intrinsicWeakMapSet, wasmPosixKernelRuntimeAccess, [ this, { gate: this.#kernelEntryGate, instance: () => this.#instance, memory: () => this.#memory, groupMemory: (resource: bigint) => this.#groupMemoryResources.memory(resource), onGroupMemoryDropped: (listener: (resource: bigint) => void) => { this.#groupMemoryDropped = listener; }, module: () => this.#module, directTls: () => this.#directTls, directGrowGate: () => this.#directGrowGate, directImports: () => this.#directImports, setDirectHostInterest: (probe: () => boolean) => { this.#directHostInterest = probe; }, directPoisonIfHolder: (owner: number) => this.#directPoisonIfHolder?.(owner) === 1, setDirectLockHolderName: (name: (owner: number) => string | undefined) => { this.#directLockHolderName = name; }, }, ], )",
    disposition: "kernel-control",
    why: "The package-private WeakMap grants only the dedicated worker access to this wrapper's exact gate, gated instance, and memory, plus group backings by the resource Rust issued (never kernel memory) for the worker's own device adapters, and a listener that hears which resource Rust dropped; none is exported from the public package surface. For direct syscalls it also grants the kernel Module, TLS layout, kernel-memory grow-gate address and import list a process Worker's own kernel instance needs, plus raw lock-poison and lock-holder reads and a lock-change wait that touch only the kernel lock's atomics.",
  },
  {
    key: "host/src/supervised-worker-adapter.ts::SupervisedWorkerAdapter.#sendPreparation::kernel-memory-escape::this.#port.postMessage({ type: \"prepare\", preparation })",
    disposition: "kernel-control",
    why: "The kernel Worker's adapter for Workers the Worker supervisor owns (host/src/supervised-worker-adapter.ts). It transports a process or thread init, or the spare preparation (the shared kernel Memory and Module, for a spare to instantiate its own kernel instance), to the supervisor by structured clone, where the supervisor's ordinary Worker adapter hands it on to the Worker exactly as the kernel Worker's adapter did before (worker-entry.ts, worker-entry-browser.ts). The guest program receives the syscall trampoline, never the Memory.",
  },
  {
    key: "host/src/supervised-worker-adapter.ts::SupervisedWorkerAdapter.createWorker::kernel-memory-escape::channel.port1.postMessage(workerData)",
    disposition: "kernel-control",
    why: "The kernel Worker's adapter for Workers the Worker supervisor owns (host/src/supervised-worker-adapter.ts). It posts a process or thread init, which may carry the in-thread kernel's shared Memory, by structured clone on the Worker's own channel from the kernel Worker; the supervisor only hands the channel's other end to the Worker (KernelPortMessage), so the init reaches the Worker as it did when the kernel Worker owned it (worker-entry.ts, worker-entry-browser.ts) and the supervisor never receives it. The guest program receives the syscall trampoline, never the Memory.",
  },
  {
    key: "host/src/thread-workers.ts::<module>::kernel-memory-escape::host.createWorker(init)",
    disposition: "kernel-control",
    why: "The one launcher of pthread Workers for both hosts. Its init may carry the in-thread kernel's shared Memory (CentralizedKernelWorker.directAttachment), and host.createWorker is the entry's supervised adapter, reviewed above. The guest program receives the syscall trampoline, never the Memory.",
  },
  {
    key: "host/src/supervised-worker-adapter.ts::SupervisedWorkerAdapter.setSparePreparation::kernel-memory-store::this.#preparation = preparation",
    disposition: "kernel-control",
    why: "The kernel Worker's adapter for Workers the Worker supervisor owns (host/src/supervised-worker-adapter.ts). It transports a process or thread init, or the spare preparation (the shared kernel Memory and Module, for a spare to instantiate its own kernel instance), to the supervisor by structured clone, where the supervisor's ordinary Worker adapter hands it on to the Worker exactly as the kernel Worker's adapter did before (worker-entry.ts, worker-entry-browser.ts). The guest program receives the syscall trampoline, never the Memory.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-memory-escape::new WebAssembly.Instance(kmod, stubImports(sigs, kmem5))",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-memory-store::kmem5 = kernelMemory(sigs)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-pointer-export-bypass::selfAttach(k, kmem, workerData.pid, workerData.owner)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-pointer-export-bypass::selfAttach(proc2, kmem2, pid2, owner2)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-pointer-export-bypass::selfAttach(proc2b, kmem2, pid2, 1)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-view-store::word2 = new Int32Array(kmem2.buffer, Number(kernel2.kernel_direct_bkl_addr()), 1)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-view-store::word5 = new Int32Array(kmem5.buffer, Number(kernel5.kernel_direct_bkl_addr()), 1)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-view::new Int32Array(kmem2.buffer, Number(kernel2.kernel_direct_bkl_addr()), 1)",
    disposition: "kernel-read",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-view::new Int32Array(kmem5.buffer, Number(kernel5.kernel_direct_bkl_addr()), 1)",
    disposition: "kernel-read",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::wasm-instance-authority::new WebAssembly.Instance(kmod, stubImports(sigs, kmem5))",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/wasm-types.mjs::lockObserver::kernel-memory-escape::new WebAssembly.Instance(kmod, stubImports(sigs, kmem))",
    disposition: "kernel-control",
    why: "Test lock observer under tests/kernel-sync/ (wasm-types.mjs lockObserver), standing in for the Worker supervisor's: a kernel instance on the check's own kernel memory that never attaches, runs on the kernel's observer stack and calls only the lock-observer exports. In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/wasm-types.mjs::lockObserver::wasm-instance-authority::new WebAssembly.Instance(kmod, stubImports(sigs, kmem))",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "Test lock observer under tests/kernel-sync/ (wasm-types.mjs lockObserver), standing in for the Worker supervisor's: a kernel instance on the check's own kernel memory that never attaches, runs on the kernel's observer stack and calls only the lock-observer exports. In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::kernel-export-direct-use::(kernel.kernel_direct_bkl_addr as () => number)()",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory only to wait (Atomics.waitAsync) on the one lock word whose aligned, range-checked index kernel_direct_bkl_addr reported; it never writes kernel memory from JavaScript, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::kernel-export-direct-use::this.#holder = kernel.kernel_direct_lock_holder as () => number",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory only to wait (Atomics.waitAsync) on the one lock word whose aligned, range-checked index kernel_direct_bkl_addr reported; it never writes kernel memory from JavaScript, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::kernel-export-direct-use::this.#poisonIfHolder = kernel.kernel_direct_poison_if_holder as (owner: number) => number",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory only to wait (Atomics.waitAsync) on the one lock word whose aligned, range-checked index kernel_direct_bkl_addr reported; it never writes kernel memory from JavaScript, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::kernel-export-direct-use::this.#prepareWait = kernel.kernel_direct_bkl_prepare_wait as () => number",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory only to wait (Atomics.waitAsync) on the one lock word whose aligned, range-checked index kernel_direct_bkl_addr reported; it never writes kernel memory from JavaScript, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.holder::kernel-export-direct-use::this.#holder()",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory only to wait (Atomics.waitAsync) on the one lock word whose aligned, range-checked index kernel_direct_bkl_addr reported; it never writes kernel memory from JavaScript, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.poisonIfHolder::kernel-export-direct-use::this.#poisonIfHolder(owner)",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory only to wait (Atomics.waitAsync) on the one lock word whose aligned, range-checked index kernel_direct_bkl_addr reported; it never writes kernel memory from JavaScript, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.waitUntilNotHeldBy::kernel-export-direct-use::this.#prepareWait()",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory only to wait (Atomics.waitAsync) on the one lock word whose aligned, range-checked index kernel_direct_bkl_addr reported; it never writes kernel memory from JavaScript, and no guest receives the instance or the Memory.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::wasm-instance-authority::new WebAssembly.Instance(kmod, stubImports(sigs, kmem))",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    count: 5,
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::wasm-instance-authority::new WebAssembly.Instance(kmod, stubImports(sigs, kmem2))",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    count: 3,
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::wasm-instance-authority::new WebAssembly.Instance(kmod, stubImports(sigs, kmem3))",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    count: 2,
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/wasm-types.mjs::kernelMemory::wasm-memory-authority::new WebAssembly.Memory({ initial: m.initial, maximum: m.maximum ?? 16384, shared: true })",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel.kernel_create_process()",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel2.kernel_create_process()",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-export-direct-use::kernel3.kernel_create_process()",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-memory-escape::new WebAssembly.Instance(kmod, stubImports(sigs, kmem))",
    disposition: "kernel-control",
    count: 5,
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-memory-escape::new WebAssembly.Instance(kmod, stubImports(sigs, kmem2))",
    disposition: "kernel-control",
    count: 3,
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-memory-escape::new WebAssembly.Instance(kmod, stubImports(sigs, kmem3))",
    disposition: "kernel-control",
    count: 2,
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-memory-store::kmem = kernelMemory(sigs)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-memory-store::kmem2 = kernelMemory(sigs)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-memory-store::kmem3 = kernelMemory(sigs)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-pointer-export-bypass::selfAttach(proc, kmem, pid)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::<module>::kernel-pointer-export-bypass::selfAttach(proc3, kmem3, pid3)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/direct-kernel-check.mjs::start::kernel-memory-escape::new Worker(new URL(import.meta.url), { workerData: data })",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/wasm-types.mjs::kernelMemory::kernel-memory-return::return new WebAssembly.Memory({ initial: m.initial, maximum: m.maximum ?? 16384, shared: true });",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/wasm-types.mjs::selfAttach::kernel-view-escape::Atomics.compareExchange(words, boot >>> 2, 0, 1)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/wasm-types.mjs::selfAttach::kernel-view-escape::Atomics.store(words, boot >>> 2, 0)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/wasm-types.mjs::selfAttach::kernel-view::new Int32Array(kmem.buffer)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/wasm-types.mjs::selfAttach::kernel-write::Atomics.compareExchange(words, boot >>> 2, 0, 1)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/wasm-types.mjs::selfAttach::kernel-write::Atomics.store(words, boot >>> 2, 0)",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/wasm-types.mjs::stubImports::kernel-memory-return::env",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "tests/kernel-sync/wasm-types.mjs::stubImports::kernel-memory-store::env[imp.name] = memory",
    disposition: "kernel-control",
    why: "In-thread kernel lock check under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script and its own worker_threads, as process Workers do; no Kandelo runtime, guest program or persistent realm receives them, and only pass/fail lines leave.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.#compareProcessSnapshot::kernel-memory-escape::new IntrinsicWasmInstance(module, { env: { kernel: memory, process: processMemory }, })",
    disposition: "rust-lent",
    why: "Only the fixed structurally audited read-only comparator borrows the two existing Memories after whole-range and exact-generation proof. No start, store, defined memory, external callback, cached Instance or escaping export is admitted.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.#compareProcessSnapshot::wasm-instance-authority::new IntrinsicWasmInstance(module, { env: { kernel: memory, process: processMemory }, })",
    disposition: "rust-lent",
    authorityOwner: "kernel",
    why: "This exact native Instance has read authority over the Rust-lent kernel snapshot and validated process span. It imports both existing memories, exports only comparison, writes nothing, and remains local to this synchronous borrow; native reclamation is measured separately.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.#createKernelMemory::kernel-memory-return::return memory;",
    disposition: "kernel-control",
    why: "The private factory returns its newly constructed kernel Memory after recording scalar actual-constructor metadata; it exposes no new public authority.",
  },
  {
    key: "host/src/process-memory-views.ts::<module>::wasm-authority-escape::WebAssembly.Memory.prototype",
    disposition: "kernel-read",
    why: "Module initialization captures only the native buffer getter to authenticate caller process Memory. It retains no Memory instance or buffer; explicit grouped roots take the virtual path and cannot masquerade as native buffer objects.",
  },
  {
    key: "host/src/process-atomic-word.ts::<module>::wasm-authority-escape::WebAssembly.Memory.prototype",
    disposition: "kernel-read",
    why: "The Worker-local atomic accessor captures only the native buffer getter to authenticate each ordinary process Memory before constructing one fresh word view. The capture retains no Memory instance or buffer; grouped roots use checked virtual operations and cannot enter the native branch as fabricated Memory values.",
  },
  {
    key: "host/src/process-memory-descriptor.ts::<module>::wasm-authority-escape::WebAssembly.Memory.prototype",
    disposition: "kernel-control",
    why: "The Worker-only descriptor codec captures the intrinsic buffer getter to reject fabricated Memory values before binding exact admitted backing/root/scratch identities. This prototype capture retains no Memory instance or buffer and grants no group admission or retirement authority.",
  },

  {
    key: "host/src/process-snapshot-comparator.ts::<module>::wasm-authority-escape::WebAssembly.Memory.prototype",
    disposition: "kernel-read",
    why: "The module captures only the native buffer getter for genuine Memory authentication; no Memory instance or view is retained here.",
  },
  {
    key: "host/src/process-snapshot-comparator.ts::currentBufferShape::kernel-view::new IntrinsicUint8Array(buffer)",
    disposition: "kernel-read",
    why: "The captured native Memory getter authenticates this backing before the ephemeral base-class view is constructed. The view only measures the native shared span, is never cached or returned, and performs no copy or write.",
  },
  {
    key: "host/src/process-snapshot-comparator.ts::currentBufferShape::kernel-view-escape::intrinsicApply(intrinsicTypedArrayByteLength, view, [])",
    disposition: "kernel-read",
    why: "Only the captured native typed-array length getter observes this synchronous local view. The helper returns scalar shape metadata without retaining the view, buffer or Memory, including when no global SharedArrayBuffer constructor exists.",
  },
  {
    key: "host/src/process-snapshot-comparator.ts::lookupComparisonMemoryShape::kernel-memory-escape::intrinsicApply(intrinsicWeakMapGet, memoryShapes, [memory])",
    disposition: "kernel-read",
    why: "The private WeakMap lookup returns only frozen scalar constructor metadata; the Memory is a weak key and never enters a value or compiled-module cache.",
  },
  {
    key: "host/src/process-snapshot-comparator.ts::recordComparisonMemoryShape::kernel-memory-escape::intrinsicApply(intrinsicWeakMapGet, memoryShapes, [memory])",
    disposition: "kernel-read",
    why: "This exact weak lookup checks that scalar descriptor admission cannot change for an existing genuine Memory; no native reference escapes.",
  },
  {
    key: "host/src/process-snapshot-comparator.ts::recordComparisonMemoryShape::kernel-memory-escape::intrinsicApply(intrinsicWeakMapSet, memoryShapes, [memory, shape])",
    disposition: "kernel-read",
    why: "Only known constructor sites record exact frozen scalar descriptors under a weak Memory key. Values contain no Memory, buffer, Instance or function, so the record does not strongly own a process generation.",
  },
  {
    key: 'host/src/browser-process-memory-factory.ts::createProcessMemory::wasm-memory-authority::new WebAssembly.Memory(request.ptrWidth === 8 ? { initial: BigInt(request.initialPages), maximum: BigInt(request.maximumPages), shared: true, address: "i64", } as unknown as WebAssembly.MemoryDescriptor : { initial: request.initialPages, maximum: request.maximumPages, shared: true, })',
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This self-contained constructor creates only the admitted guest address space, normally in a disposable realm and once in its owner after native constructor exhaustion. It has no kernel imports or kernel memory; the allocator validates and records fresh process ownership before exposing it.",
  },
  ...reviewedScalarKernelExportCalls,
  {
    key: "host/src/host-adapter-manifest.ts::<module>::wasm-authority-escape::WebAssembly.Memory.prototype",
    disposition: "kernel-read",
    why: "Module initialization passes the intrinsic Memory prototype directly to the captured descriptor lookup so the manifest reader can authenticate and measure a genuine current kernel buffer; no Memory instance or buffer is retained.",
  },
  {
    key: "host/src/kernel-entry-gate.ts::<module>::wasm-authority-escape::WebAssembly.Instance.prototype",
    disposition: "kernel-control",
    why: "Module initialization passes the intrinsic Instance prototype directly to the captured descriptor lookup so the gate can authenticate raw engine instances without retaining an instance or exports namespace.",
  },
  {
    key: "host/src/kernel-entry-gate.ts::createFrozenKernelInstanceFacade::wasm-authority-escape::intrinsicWasmInstancePrototype",
    disposition: "kernel-control",
    why: "The frozen façade deliberately has the intrinsic Instance prototype for nominal compatibility, but it is a slotless plain object: the captured intrinsic exports getter rejects it and only the gate's private WeakMaps authorize it.",
  },
  {
    key: "host/src/kernel-scratch.ts::<module>::wasm-authority-escape::WebAssembly.Memory.prototype",
    disposition: "scratch-core",
    why: "Module initialization passes the intrinsic Memory prototype directly to the captured descriptor lookup; the resulting getter authenticates current buffers inside checked scratch operations and exposes no Memory authority.",
  },
  {
    key: "host/src/kernel-worker.ts::<module>::wasm-authority-escape::WebAssembly.Memory.prototype",
    disposition: "kernel-control",
    why: "The dedicated worker captures the intrinsic Memory buffer getter before callbacks can mutate built-ins; this exact prototype access retains no Memory instance or backing buffer.",
  },
  {
    key: "host/src/kernel.ts::<module>::wasm-authority-escape::WebAssembly.Memory.prototype",
    disposition: "kernel-control",
    why: "The kernel wrapper captures the intrinsic Memory buffer getter before any host hook runs so later range checks cannot be redirected to a fake buffer; no Memory instance is captured here.",
  },
  {
    key: "host/src/kernel.ts::<module>::wasm-authority-escape::WebAssembly.Instance.prototype",
    disposition: "kernel-control",
    why: "The kernel wrapper passes the intrinsic Instance prototype directly to a captured descriptor lookup so raw engine exports can be authenticated before gate construction; it retains no instance or namespace.",
  },
  {
    key: "packages/registry/spidermonkey/node-compat/adapter.js::evalScriptAsFunction::dynamic-code-contract::(0, eval)(source + '\\n//# sourceURL=' + filename)",
    disposition: "non-kernel",
    why: "The SpiderMonkey Node-compat adapter intentionally evaluates package JavaScript as its documented script-loader boundary; it is outside the kernel worker and receives no kernel WebAssembly authority.",
  },
  {
    key: "tests/runtime-workarounds/JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE/repro/repro.mjs::<module>::dynamic-code-contract::(0, eval)(script)",
    disposition: "non-kernel",
    why: "The standalone Bun reproduction runs the script of the page next to it, so that both are one reproduction. It contains no Kandelo code and has no kernel memory.",
  },
  {
    key: "tests/runtime-workarounds/JSC-OMG-REUSES-MEMORY-SIZE-ACROSS-ATOMICS/repro/repro.mjs::<module>::dynamic-code-contract::(0, eval)(script)",
    disposition: "non-kernel",
    why: "The standalone Bun reproduction runs the script of the page next to it, so that both are one reproduction. It contains no Kandelo code and has no kernel memory.",
  },
  {
    key: "scripts/node-core-survey/supplemental/test-kandelo-dynamic-parser-formats.js::<module>::dynamic-code-contract::eval(source)",
    disposition: "non-kernel",
    why: "The survey compiles only the parser inputs declared in this fixture using direct eval. The fixture runs in a test Node process with no kernel memory authority.",
  },
  {
    key: "scripts/node-core-survey/supplemental/test-kandelo-dynamic-parser-formats.js::<module>::dynamic-code-contract::(0, eval)(source)",
    disposition: "non-kernel",
    why: "The survey compiles the same fixture-local parser inputs through indirect eval in the test Node process.",
  },
  {
    key: "scripts/node-core-survey/supplemental/test-kandelo-dynamic-parser-formats.js::<module>::dynamic-code-contract::new Function(source)",
    disposition: "non-kernel",
    why: "The survey compiles the same fixture-local parser inputs through Function in the test Node process.",
  },
  {
    key: "scripts/node-core-survey/supplemental/test-kandelo-private-brand-lexical-name.js::<module>::dynamic-code-contract::eval(`(class Explicit ${body})`)",
    disposition: "non-kernel",
    why: "The survey combines a fixed class body with an explicit class name to check the diagnostic in the test Node process.",
  },
  {
    key: "scripts/node-core-survey/supplemental/test-kandelo-private-brand-lexical-name.js::<module>::dynamic-code-contract::eval(`const Inferred = class ${body}; Inferred`)",
    disposition: "non-kernel",
    why: "The survey combines the fixed class body with an inferred name to check the diagnostic in the test Node process.",
  },
  {
    key: "scripts/node-core-survey/supplemental/test-kandelo-private-brand-lexical-name.js::<module>::dynamic-code-contract::eval(`(class ${body})`)",
    disposition: "non-kernel",
    why: "The survey compiles the fixed class body without a name to check the diagnostic in the test Node process.",
  },
  {
    key: "scripts/node-core-survey/supplemental/test-kandelo-private-brand-lexical-name.js::<module>::dynamic-code-contract::eval(`const key = 'computed-name'; ({ [key]: class ${body} })[key]`)",
    disposition: "non-kernel",
    why: "The survey combines the fixed class body with a computed name to check the diagnostic in the test Node process.",
  },
  {
    key: "scripts/node-core-survey/supplemental/test-kandelo-private-brand-lexical-name.js::<module>::dynamic-code-contract::eval(`(class BeforeRename ${body})`)",
    disposition: "non-kernel",
    why: "The survey compiles the fixed class body before changing the public name to check the diagnostic in the test Node process.",
  },
  {
    key: "scripts/node-core-survey/supplemental/test-kandelo-private-field-read-identity.js::Holder.readFromEval::dynamic-code-contract::eval('receiver.#π')",
    disposition: "non-kernel",
    why: "The survey evaluates a fixed private-field expression against fixture-created receivers in the test Node process.",
  },
  {
    key: "scripts/node-core-survey/supplemental/test-kandelo-native-function-source.js::<module>::dynamic-code-contract::eval(probe)",
    disposition: "non-kernel",
    why: "The survey evaluates a fixed function-source probe in the test Node process to compare it with the same probe in the VM and Worker.",
  },
  {
    key: "apps/browser-demos/test/fixtures/browser-process-memory-churn-worker.ts::newBallast::wasm-memory-authority::new WebAssembly.Memory({ initial: 1, maximum: BALLAST_PAGES, shared: true })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The churn test's ballast fills WebKit's reservation pool with one-page shared memories in its own dedicated test Worker, then drops some so churn runs near the limit. No kernel, guest program or persistent realm receives them; only scalar counts leave the Worker.",
  },
  {
    key: "apps/browser-demos/public/terminate-atomics-worker.js::<module>::wasm-memory-authority::new WebAssembly.Memory({ initial: pages, maximum: 16384, shared: true })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "This isolated browser diagnostic creates only its disposable Atomics termination test memory.",
  },
  {
    key: "tests/runtime-workarounds/JSC-TERMINATE-ATOMICS-WAIT-LEAK/repro/repro.mjs::blockedWorker::wasm-memory-authority::new WebAssembly.Memory({ initial: 256, maximum: 16384, shared: true })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "This standalone runtime-workaround reproduction contains no Kandelo code; it creates only the disposable memory its blocked test worker waits on.",
  },
  {
    key: "tests/runtime-workarounds/LLVM-WASM-CFG-REACHABILITY-COST/repro/check.cjs::check::wasm-instance-authority::new WebAssembly.Instance(new WebAssembly.Module(wasm))",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "This standalone compiler reproduction contains no Kandelo code; it instantiates only its generated state machine to check its results.",
  },
  {
    key: "tests/runtime-workarounds/JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN/repro/faithful-kernel.js::runProcess::wasm-memory-authority::new WebAssembly.Memory({ initial: INITIAL, maximum: MAXIMUM, shared: true })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "This standalone runtime-workaround reproduction contains no Kandelo code; it creates only the disposable memory its simulated process and threads share.",
  },
  {
    key: "tests/runtime-workarounds/JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN/repro/faithful-process.js::<module>::wasm-instance-authority::new WebAssembly.Instance(new WebAssembly.Module(WASM_BYTES), { env: { memory } })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "This standalone runtime-workaround reproduction binds its probe module to the disposable memory the reproduction's kernel worker created.",
  },
  {
    key: "tests/runtime-workarounds/JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN/repro/faithful-thread.js::<module>::wasm-instance-authority::new WebAssembly.Instance(new WebAssembly.Module(WASM_BYTES), { env: { memory } })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "This standalone runtime-workaround reproduction binds its probe module to the disposable memory the reproduction's kernel worker created.",
  },
  {
    key: "apps/browser-demos/public/wasm-memory-reclaim-worker.js::makeCommittedSharedMemory::wasm-memory-authority::new WebAssembly.Memory({ initial: 1, maximum: MAX_PAGES, shared: true, })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "This isolated browser diagnostic creates disposable shared memory solely to measure reclamation.",
  },
  {
    key: "apps/browser-demos/test/epoll-repro.ts::main::wasm-memory-authority::new WebAssembly.Memory({ initial: 17, maximum: MAX_PAGES, shared: true })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This browser epoll reproduction creates its test process memory, not the kernel's linear memory.",
  },
  {
    key: "apps/browser-demos/test/fixtures/borrowed-active-side-replay-browser-worker.ts::<module>::wasm-instance-authority::new WebAssembly.Instance(mainModule, { ...forkTables, env: { memory, ...mainEnv }, kernel: { kernel_fork: finishBorrowedFork }, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This isolated browser worker instantiates the user process's main fork-replay module against the request-owned process memory and wrapped continuation imports.",
  },
  {
    key: "apps/browser-demos/test/fixtures/borrowed-active-side-replay-browser-worker.ts::<module>::wasm-instance-authority::new WebAssembly.Instance(sideModule, { ...forkTables, env: { memory, ...sideEnv }, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This isolated browser worker instantiates the user process's side module against the same request-owned process memory and activation-specific replay imports.",
  },
  {
    key: 'apps/browser-demos/test/fixtures/borrowed-fork-replay-browser-worker.ts::<module>::wasm-instance-authority::new WebAssembly.Instance(module, { ...runtime.extensionImports, env: { memory, ...runtime.envImports, }, kernel: { kernel_fork: () => { if (runtime.coordinator.phaseName() !== "child-replay") { throw new Error( `borrowed browser child reached fork while ` + runtime.coordinator.phaseName(), ); } runtime.coordinator.finishReplay(); return 0; }, }, })',
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This isolated browser worker instantiates one user process replay activation against request-owned memory and the test runtime's wrapped fork imports.",
  },
  {
    key: "apps/browser-demos/test/fixtures/reusable-kernel-export-stack-worker.ts::runProbe::wasm-instance-authority::WebAssembly.instantiate(module, imports)",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "This exact dedicated test-worker site is injected through the module-secret kernel harness and retains the raw instance only long enough to verify returning kernel exports restore the Wasm shadow stack; production still publishes only the gated facade.",
  },
  {
    key: "apps/browser-demos/test/fixtures/opfs-overlay-prototype-client-worker.ts::openPrototype::wasm-memory-authority::new WebAssembly.Memory({ initial: 256, maximum: 16384, shared: true })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The isolated overlay prototype worker creates its own disposable shared memory; it does not receive the running kernel's memory.",
  },
  {
    key: "apps/browser-demos/test/fixtures/opfs-overlay-prototype-client-worker.ts::openPrototype::wasm-instance-authority::WebAssembly.instantiate(module, imports)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The isolated overlay prototype instance receives only its test-owned memory and storage imports, never a running kernel instance.",
  },
  {
    key: "benchmarks/measure-fork-memory-components.mjs::measureSharedMemoryWorker::wasm-memory-authority::new WebAssembly.Memory({ initial: MEMORY_PAGES, maximum: MEMORY_PAGES, shared: true, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This standalone measurement allocates one disposable process-sized shared memory to isolate Worker/module transfer RSS from fork cloning.",
  },
  {
    key: "benchmarks/measure-fork-memory-components.mjs::measureClone::wasm-memory-authority::new WebAssembly.Memory({ initial: MEMORY_PAGES, maximum: MEMORY_PAGES, shared: true, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    count: 2,
    why: "These two standalone measurement allocations are the disposable parent and child process memories used to compare full and sparse cloning RSS.",
  },
  {
    key: 'host/src/process-memory.ts::ProcessMemoryAllocator.createMemory::wasm-memory-authority::new WebAssembly.Memory({ initial: BigInt(request.initialPages), maximum: BigInt(request.maximumPages), shared: true, address: "i64", } as unknown as WebAssembly.MemoryDescriptor)',
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The memory64 branch creates one allocator-owned process generation and immediately records its exact ownership and byte charge.",
  },
  {
    key: "host/src/process-memory.ts::ProcessMemoryAllocator.createMemory::wasm-memory-authority::new WebAssembly.Memory({ initial: request.initialPages, maximum: request.maximumPages, shared: true, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The memory32 branch creates one allocator-owned process generation and immediately records its exact ownership and byte charge.",
  },
  {
    key: "images/vfs/lib/kandelo-image-fs.ts::KandeloImageFs.create::wasm-instance-authority::new WebAssembly.Instance( new WebAssembly.Module( moduleBytes.buffer.slice( moduleBytes.byteOffset, moduleBytes.byteOffset + moduleBytes.byteLength, ) as ArrayBuffer, ), )",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The image-builder bridge instantiates `kandelo_image_module32.wasm`, a no_std module whose import object is ABSENT -- the second argument is not passed at all, so it declares no imports and receives none. It owns its own linear memory, holds the image tree being BUILT, and is addressed only through its `sm_*` exports; it runs in whatever context builds an image (a build script, a test, or a browser page) and reaches neither kernel memory nor any guest's. The bytes it instantiates come from `installModuleBytes`, which exists because the browser cannot read the module off disk the way Node can.",
  },
  {
    key: 'host/src/program-policy-worker.ts::inspectPolicyInWorker::wasm-memory-authority::new WebAssembly.Memory({ initial: 32, maximum: request.memoryPages })',
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "Each disposable metadata worker creates private nonshared memory. Its maximum and independent source copies are charged before launch; it receives neither kernel nor guest linear memory and returns only an independent fixed-size record.",
  },
  {
    key: 'host/src/program-policy-worker.ts::inspectPolicyInWorker::wasm-instance-authority::new WebAssembly.Instance(request.module, { env: { memory } })',
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This is the small Rust metadata module, not a kernel. The sole supplied import is freshly created private worker memory, with no filesystem, OPFS, process or device capabilities. Worker retirement owns the entire instance after success, refusal, cancellation or parser allocation failure.",
  },
  {
    key: 'images/vfs/lib/kandelo-image-fs.ts::KandeloImageFs.instantiatePositioned::wasm-instance-authority::new WebAssembly.Instance(module, { env })',
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The positioned image composer checks exactly six byte-transport imports, owns its private nonshared module memory, and lends bounded windows to a token-bound target. It cannot access a running kernel instance; Rust owns format construction and verification.",
  },
  {
    key: "host/src/dylink.ts::instantiateSharedLibrarySteps.create::wasm-instance-authority::new WebAssembly.Instance(created, instanceImports)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "Instantiates a user process's dynamically linked shared library with that activation's wrapped process imports. The optional synchronous wrapper binds stack capture to the owning module; the instantiation never receives kernel memory.",
  },
  {
    key: "host/src/fork-anyref-transit.ts::ForkAnyrefTransitTable.constructor::wasm-instance-authority::new WebAssembly.Instance(compileProviderModule())",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The fork transit provider has no imports or linear memory and owns only the process worker's temporary externref table.",
  },
  {
    key: "host/src/memory-fill.ts::fillerFor::wasm-instance-authority::new WebAssembly.Instance(module, { m: { m: memory } })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This stateless helper imports one shared wasm32 process or group memory that its caller already holds and exports a single memory.fill function. Its module is a fixed byte array checked against its source text by memory-fill.test.ts: no start function, data, table, globals, growth or callbacks. The kernel's memory64 Memory cannot satisfy the wasm32 import, so linking fails and the caller keeps its typed-array fill. It creates no Memory and owns no lifecycle: the function is cached in a WeakMap keyed by the Memory, so it is released with that Memory. Callers do their own bounds checks first.",
  },
  {
    key: "host/src/group-memory-resources.ts::GroupMemoryResources.create::wasm-instance-authority::new WebAssembly.Instance(scanModule ??= new WebAssembly.Module(GROUP_MEMORY_SCAN_BYTES), { env: { memory } })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "This stateless kernel scanner imports only the exact Rust-issued foreign group backing. The generator permits integer control flow and seq-cst atomic loads, rejecting writes, growth, callbacks, start/data initialization and instance state access. It creates no Memory or lifecycle owner. The resource holder keeps its function until Rust requests that exact resource's disposal; the shared compiled module retains no backing. Rust still validates entries and owns publication, custody and reclamation. No main-thread or persistent realm receives this binding.",
  },
  {
    key: "host/src/group-memory-resources.ts::GroupMemoryResources.create::wasm-memory-authority::new IntrinsicGroupMemory({ initial, maximum, shared: true })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The disposable kernel Worker constructs the exact foreign backing resource issued by Rust after its group budget is admitted. This adapter retains only platform Memory/store objects and performs raw byte, growth and atomic operations; Rust owns images, page choice, mappings and retirement. The backing never reaches a persistent or main-thread realm.",
  },
  {
    key: "host/src/memory-group-notification.ts::prepared::wasm-instance-authority::new WebAssembly.Instance(module, { env: { memory }, [G.MEMORY_GROUP_HOST_ACCESS_MODULE]: { publish: () => { if (!publication) return 1; try { publication.publish(); return 0; } catch (error) { publication.failed = true; publication.error = error; return 1; } } } })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The normal Rust SDK primitive imports only an admitted foreign backing and one synchronous bounded publication callback. It creates no Memory and owns no allocation, identity, budgets or lifecycle. The generator rejects start/data initialization, memory/table growth and mutable instance writes. Rust owns translation, FIFO selection and lock cleanup. The callback catches native failures and reports status without unwinding through Rust; its exception/object references are cleared on return. It grants no kernel-entry or pointer authority. Weak-key caches retain actual platform bindings only.",
  },
  {
    key: "tests/runtime-workarounds/JSC-GROUP-MUTEX-STORE-STALL/repro/contender.js::<module>::wasm-instance-authority::new WebAssembly.Instance(data.module,{env:{memory:data.memory}})",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "Standalone reproduction with no Kandelo code: each disposable contender imports only the probe's private byte-zero mutex memory and exposes no platform imports or retirement authority.",
  },
  {
    key: "tests/runtime-workarounds/JSC-GROUP-MUTEX-STORE-STALL/repro/owner.js::<module>::wasm-instance-authority::new WebAssembly.Instance(module,{env:{memory}})",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "Standalone reproduction with no Kandelo code: the disposable owner binds only the generated probe module to its own shared memory for a native-store control, with no kernel or process capabilities.",
  },
  {
    key: "tests/runtime-workarounds/JSC-GROUP-MUTEX-STORE-STALL/repro/owner.js::<module>::wasm-memory-authority::new WebAssembly.Memory({initial:8192,maximum:8192,shared:true})",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "Standalone reproduction with no Kandelo code: this bounded 512 MiB probe backing belongs only to disposable test Workers, never a running Kandelo machine or persistent UI realm.",
  },
  {
    key: "host/src/fork-worker-import-exceptions.ts::buildFatalTrap::wasm-instance-authority::new WebAssembly.Instance(new WebAssembly.Module(bytes))",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This closed import-free helper has no memory and exposes only the unconditional trap used for Worker exception semantics.",
  },
  {
    key: "packages/registry/glib/tests/interface-init/run.mjs::<module>::wasm-instance-authority::WebAssembly.instantiate(readFileSync(process.argv[2]), {})",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This standalone Node source-control runner instantiates only its private interface-init fixture with an empty import object, so it receives no kernel or process Memory. check-interface-init-contract.sh links the callback, registration, invocation and source-extracted thunk translation units freestanding with --no-entry and only run_case/calls exports; it admits no unresolved imports. The instance owns only fixture-local storage and is never published to the host runtime.",
  },
  {
    key: "packages/registry/glib/tests/class-handler/run.mjs::<module>::wasm-instance-authority::new WebAssembly.Instance(module,{})",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This standalone source-isolated callback control accepts only private import-free fixture modules, explicitly checks WebAssembly.Module.imports is empty, and instantiates each with an empty import object. The separate-TU freestanding build exports only run_case and provides no host, kernel or process Memory. Every instance and its fixture-local storage stay inside this Node control; normal real-library guest execution is tested separately.",
  },
  {
    key: "packages/registry/gtk3/tests/run-application-default-vfuncs.mjs::<module>::wasm-instance-authority::WebAssembly.instantiate(bytes, {})",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This standalone Node source-control runner instantiates the before/after GtkApplicationImpl default-vfunc fixture with an empty import object, so it receives no kernel or process Memory. check-application-default-vfuncs.sh extracts the pinned class/default definitions and links them with a separate sentinel-checking caller freestanding, with --no-entry and only run_case exported; it admits no unresolved imports. Each instance owns only private fixture storage and remains local to this runner.",
  },
  {
    key: "packages/registry/gtk3/tests/run-a11y-signal-contracts.mjs::<module>::wasm-instance-authority::WebAssembly.instantiate(bytes, {})",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This standalone Node source-control runner instantiates the before/after GTK accessibility handler fixture with an empty import object, so it receives no kernel or process Memory. check-a11y-signal-contracts.sh links the extracted handler-definition recorders with a separate marshaller-type caller freestanding, with --no-entry and only run_case/recorded_arg exported; it admits no unresolved imports. Each instance owns only private fixture storage and remains local to this runner.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#createKernelMemory::wasm-memory-authority::new IntrinsicWasmMemory({ initial: intrinsicBigInt(initialPages), maximum: intrinsicBigInt(maximumPages), shared: true, address: "i64", } as unknown as WebAssembly.MemoryDescriptor)',
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why:
      "This true-private memory64 branch creates the dedicated kernel linear memory at the kernel Wasm's declared minimum, with the host memory profile's ceiling.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.#createKernelMemory::wasm-memory-authority::new IntrinsicWasmMemory({ // The linker's minimum; the ceiling remains the host budget. initial: initialPages, maximum: maximumPages, shared: true, })",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why:
      "This true-private memory32 branch creates the dedicated kernel linear memory at the kernel Wasm's declared minimum, with the host memory profile's ceiling.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.init::wasm-instance-authority::intrinsicApply( intrinsicWasmInstantiate, WebAssembly, [module, importObject], )",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "The captured intrinsic instantiates the kernel module with its private kernel-memory import object.",
  },
  {
    key: 'host/src/process-memory.ts::createProcessMemory::wasm-memory-authority::new WebAssembly.Memory({ initial: BigInt(layout.initialPages), maximum: BigInt(layout.maximumPages), shared: true, address: "i64", } as unknown as WebAssembly.MemoryDescriptor)',
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This ordinary memory64 factory creates caller-owned process memory.",
  },
  {
    key: "host/src/process-memory.ts::createProcessMemory::wasm-memory-authority::new WebAssembly.Memory({ initial: layout.initialPages, maximum: layout.maximumPages, shared: true, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This ordinary memory32 factory creates caller-owned process memory.",
  },
  {
    key: "host/src/worker-main.ts::centralizedThreadWorkerMain::wasm-instance-authority::new WebAssembly.Instance(module, (threadMainImportedState?.imports ?? guardedThreadImports) as WebAssembly.Imports)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This thread worker executes a user module against the activation-owned wrapped view of that process's imports.",
  },
  {
    key: "host/src/worker-main.ts::centralizedWorkerMain::wasm-instance-authority::WebAssembly.instantiate( module, mainImportedStatePreparation.imports as unknown as WebAssembly.Imports, )",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This replay-capable main activation receives reconstructed process imports and caller-owned process memory, never kernel memory.",
  },
  {
    key: "host/src/worker-main.ts::centralizedWorkerMain::wasm-instance-authority::WebAssembly.instantiate(module, grouped ? grouped.imports(importObject, channelOffset, importFailures) : importObject)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The SDK process path receives ordinary process imports or the admitted group's guarded imports, never kernel memory.",
  },
  {
    key: "host/src/worker-main.ts::centralizedWorkerMain::wasm-instance-authority::WebAssembly.instantiate(module, importObject)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The separate WASI process path uses caller-owned native memory and explicitly refuses grouped execution.",
  },
  {
    key: "host/src/kernel-scratch.ts::intrinsicWasmMemoryBuffer::kernel-memory-escape::intrinsicMemoryBuffer(memory)",
    disposition: "scratch-core",
    why: "This is the single captured intrinsic access to a genuine WebAssembly.Memory buffer; every caller immediately applies an allocation-capacity or exact fixed-range proof.",
  },
  {
    key: "host/src/kernel-scratch.ts::OwnedKernelScratchRegion.constructor::kernel-memory-store::this.#memory = memory",
    disposition: "scratch-core",
    why: "The unforgeable region constructor stores the factory-validated kernel memory in a true private slot so every lease can recheck current bounds.",
  },
  {
    key: "host/src/kernel-scratch.ts::OwnedKernelScratchRegion.allocate::kernel-memory-escape::intrinsicApply( intrinsicWeakMapSet, ownedKernelScratchRegionOwnerships, [ region, intrinsicObjectFreeze({ memory, pointerWidth, instance: kernelInstance ?? null, }), ], )",
    disposition: "scratch-core",
    why: "The allocator records the exact factory-proven memory, pointer width, and gated instance in a module-private WeakMap so test validation can authenticate the region without exposing its pointer.",
  },
  {
    key: "host/src/kernel-scratch.ts::OwnedKernelScratchRegion.allocate::kernel-memory-escape::intrinsicObjectFreeze({ memory, pointerWidth, instance: kernelInstance ?? null, })",
    disposition: "scratch-core",
    why: "This frozen allocation-ownership record stays reachable only through the module-private WeakMap and is compared against the exact gated generation before any test region is accepted.",
  },
  {
    key: "host/src/kernel-scratch.ts::OwnedKernelScratchRegion.reserve::kernel-memory-escape::intrinsicApply( intrinsicWeakMapSet, ownedKernelScratchRegionOwnerships, [ region, intrinsicObjectFreeze({ memory, pointerWidth, instance: kernelInstance ?? null, }), ], )",
    disposition: "scratch-core",
    why: "A single-use reservation records its exact Rust-owned memory and gated generation in the same module-private ownership table before the region is returned.",
  },
  {
    key: "host/src/kernel-scratch.ts::OwnedKernelScratchRegion.reserve::kernel-memory-escape::intrinsicObjectFreeze({ memory, pointerWidth, instance: kernelInstance ?? null, })",
    disposition: "scratch-core",
    why: "This frozen reservation-ownership record is private metadata, not a caller-visible Memory escape; revocation and validation remain bound to the matching token generation.",
  },
  {
    key: 'host/src/group-memory-transport.ts::GroupMemoryTransport.constructor::scratch-address-contract::scratch',
    disposition: 'scratch-core', count: 1,
    why: 'This exact constructor argument goes only to validateKernelScratchRegionOwnership before the validated projection enters the private bridge slot. The validator checks the allocator-owned WeakMap identity, actual Memory and matching gated kernel generation; it creates no lease or pointer from the structural input.',
  },
  {
    key: 'host/src/kernel-scratch.ts::validateKernelScratchRegionOwnership::scratch-address-contract::region as object',
    disposition: 'scratch-core', count: 1,
    why: 'This type-only object projection is the exact key of the module-private allocator ownership WeakMap. The validator rejects any missing record or different gated generation before returning the nominally proven region; it neither exposes an address nor replaces the region or its methods.',
  },
  {
    key: "host/src/kernel-scratch.ts::OwnedKernelScratchRegion.allocate::scratch-allocator-call::allocator(capacity)",
    disposition: "scratch-core",
    why: "This is the sole allocator invocation; the returned pointer remains private and is validated with its requested capacity.",
  },
  {
    key: "host/src/host-adapter-manifest.ts::bufferByteLength::kernel-buffer-escape::intrinsicApply( intrinsicSharedArrayBufferByteLength, buffer, [], )",
    disposition: "kernel-read",
    why: "The captured SharedArrayBuffer byteLength getter only authenticates and measures the current kernel buffer before the fixed manifest range check; it cannot retain or mutate the buffer.",
  },
  {
    key: "host/src/host-adapter-manifest.ts::readKernelHostAdapterManifest::kernel-view::new IntrinsicDataView( buffer, pointer, HOST_ADAPTER_MANIFEST_SIZE, )",
    disposition: "kernel-read",
    why: "The fixed-size manifest view is created only after a lossless pointer conversion and complete current-buffer range proof, read synchronously, and never returned.",
  },
  {
    key: "host/src/host-adapter-manifest.ts::readKernelEmbeddedModuleBytes::kernel-view::new IntrinsicUint8Array(buffer, pointer, length)",
    disposition: "kernel-read",
    why: "The view over a module the kernel embeds (the syscall submit module or the fork resume generator) is created only after the kernel/Memory pair is authenticated, both scalars convert losslessly and the range is proven against the current buffer. It is copied immediately with the captured slice and never returned; the caller compiles only the private copy.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.init::scratch-address-contract::runtimeAccess.instance()",
    disposition: "kernel-control",
    why: "The dedicated worker retrieves the gated façade through the package-private authority; raw callable exports never leave kernel.ts.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.claimPcmTransport::kernel-export-direct-use::ptrFn()",
    disposition: "kernel-control",
    why: "This exact no-argument export returns the start of the versioned PCM transport; the claim path immediately applies lossless pointer conversion plus a complete current-memory range check before publishing the descriptor.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.claimPcmTransport::kernel-memory-escape::kernelEntryIntrinsicApply( kernelEntryIntrinsicMemoryBuffer, this.#kernelMemory!, [], )",
    disposition: "kernel-control",
    why: "The trusted Node/browser audio driver must retain the shared backing for the checked PCM control-and-ring range; the exact claim entry validates the pointer, length, shared backing, and transport header before this machine-level descriptor is published.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#createTestAuthority::scratch-address-contract::options.instance",
    disposition: "kernel-control",
    why: "The module-secret test initializer assigns this instance only after both the allocator-private region ownership check and the entry-gate ownership check prove the same exact gated generation.",
  },
  {
    key: 'host/src/kernel-worker.ts::CentralizedKernelWorker.init::scratch-region-factory-call::allocateKernelScratchRegion( this.#kernelMemory!, allocScratch, SCRATCH_SIZE, this.#kernelPointerWidth, "kernel syscall scratch", // WHY: the allocator call is scoped to this initialization entry, // but the resulting region survives it. Bind ownership to the // persistent gated generation, never the revocable scoped façade. this.#kernelInstance!, instance, )',
    disposition: "scratch-core",
    why: "The main channel region invokes allocation through the revocable init scope but binds the returned pointer and explicit channel capacity to the same generation's persistent private memory and gate owner.",
  },
  {
    key: 'host/src/kernel-worker.ts::CentralizedKernelWorker.init::scratch-region-factory-call::allocateKernelScratchRegion( this.#kernelMemory!, allocScratch, 65536, this.#kernelPointerWidth, "kernel TCP scratch", this.#kernelInstance!, instance, )',
    disposition: "scratch-core",
    why: "The TCP region invokes allocation through the revocable init scope but binds its reviewed fixed capacity to the same generation's persistent private memory and gate owner before network callbacks can use it.",
  },
  {
    key: 'host/src/kernel-worker.ts::CentralizedKernelWorker.#beginLargeTransferScratch::scratch-region-factory-call::reserveKernelScratchRegion( this.#kernelMemory!, () => ({ pointer: pointer(rawToken), capacity: capacity(rawToken), }), minimumCapacity, this.#kernelPointerWidth, "kernel reserved I/O transfer scratch", // The region factory binds allocator ownership to the persistent // gated façade. `entry` proves this reservation belongs to that exact // generation; scoped façades are deliberately non-transferable. this.#kernelInstance!, )',
    disposition: "scratch-core",
    why: "The large-I/O region binds a live Rust token's pointer and capacity to the persistent gated façade; the lexical entry proves that exact generation while the single lease is active.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#beginLargeTransferScratch::scratch-reservation-call::begin(this.toKernelPtr(minimumCapacity))",
    disposition: "scratch-core",
    count: 1,
    why: "This begins one exclusive Rust-owned I/O reservation only after the complete transfer footprint has been checked and losslessly converted to the kernel pointer width.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#beginLargeTransferScratch::scratch-reservation-call::capacity(rawToken)",
    disposition: "scratch-core",
    count: 1,
    why: "The capacity query is consumed only while the exact I/O token is live and the returned allocation capacity is rechecked against the requested complete footprint.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#beginLargeTransferScratch::scratch-reservation-call::pointer(rawToken)",
    disposition: "scratch-core",
    count: 1,
    why: "The pointer query feeds only the capacity-bearing single-use region factory while the matching Rust-owned I/O token remains live.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#cancelLargeTransferScratch::scratch-reservation-call::cancel(token)",
    disposition: "scratch-core",
    count: 1,
    why: "This settlement consumes exactly one unfinished I/O token after its lease is revoked, preventing later operations from reusing bytes under stale host authority.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.init::kernel-pointer-export-bypass::abiVersionFn()",
    disposition: "kernel-control",
    why: "This exact generated-name export takes no arguments and returns only the kernel ABI version scalar.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#runNativeFsObservedOperation::kernel-export-direct-use::pending()",
    disposition: "kernel-control",
    count: 1,
    why: "This exact zero-argument export returns only 0/1 notification readiness. The helper receives the live lexical entry, validates the result, consumes no hints, and passes no kernel-memory pointer.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#createTestAuthority::kernel-pointer-export-bypass::drain( this.#kernelPointerWidth === 8 ? 0n : 0, capacity, )",
    disposition: "kernel-control",
    why: "An allocator-owned KernelScratchExportPointer cannot represent null. This secret-capability fixed mqueue companion is the only intentional direct null call to this export and verifies Rust rejects the missing destination before consuming notification state; guarded destinations still require opaque lease tokens.",
  },

  {
    key: "host/src/kernel.ts::bufferByteLength::kernel-buffer-escape::intrinsicApply( intrinsicSharedArrayBufferByteLength, buffer, [], )",
    disposition: "kernel-read",
    why: "The captured byteLength getter authenticates and measures the current kernel buffer for page-count and range checks without retaining or mutating it.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-memory-return::memory",
    disposition: "kernel-control",
    why: "The dedicated memory is returned only as env.memory inside the private kernel import object consumed by the reviewed instantiation path or module-secret test companion.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.#createTestAuthority::kernel-memory-return::this.#buildImportObject(memory)",
    disposition: "kernel-control",
    why: "The module-secret test companion exposes this import builder only as a frozen named method; supported package entry points expose neither the companion nor a kernel Memory.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.#createTestAuthority.defineMethod::kernel-memory-escape::intrinsicObjectDefineProperty(authority, name, { configurable: false, enumerable: true, writable: false, value, })",
    disposition: "kernel-control",
    why: "This module-secret test-only boundary installs exact frozen method closures rather than a target-bearing proxy; authority and raw memory remain absent from every supported package export.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#requireApiScratch::scratch-region-factory-call::allocateKernelScratchRegion( this.#memory, allocator, WasmPosixKernel.API_SCRATCH_SIZE, this.#kernelPtrWidth, "kernel public API scratch", this.#instance!, )',
    disposition: "scratch-core",
    why: "The public-wrapper scratch region binds the private Memory, exact gated instance, pointer width, and explicit 65,536-byte allocation before any temporary API transfer.",
  },
  {
    key: 'host/src/kernel-worker.ts::CentralizedKernelWorker.#requireKgpuScratchRegion::scratch-region-factory-call::allocateKernelScratchRegion( this.#kernelMemory!, instance.exports.kernel_alloc_scratch as (size: number) => KernelPointer, KGPU_OUTBOX_CAPACITY, this.#kernelPointerWidth, "kernel kgpu scratch", this.#kernelInstance!, instance, )',
    disposition: "scratch-core",
    why: "The lazily created kgpu region allocates through the current entry's scope, binds the persistent gated generation, private Memory and the explicit outbox capacity, and is used only through synchronous checked leases for kernel_kgpu_drain and kernel_kgpu_complete.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#ensureAudioScratch::scratch-region-factory-call::allocateKernelScratchRegion( this.#memory, alloc, WasmPosixKernel.AUDIO_SCRATCH_SIZE, this.#kernelPtrWidth, "kernel audio scratch", this.#instance!, )',
    disposition: "scratch-core",
    why: "The lazily created audio region binds the same private generation and explicit capacity and is used only through synchronous checked leases.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.#getMemoryBuffer::kernel-view-return::return new IntrinsicUint8Array(wasmMemoryBuffer(this.#memory));",
    disposition: "kernel-read",
    why: "This true-private current-buffer view is returned only to the separately audited checked read and Rust-lent write helpers and never crosses a callback or promise.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.#getMemoryBuffer::kernel-view::new IntrinsicUint8Array(wasmMemoryBuffer(this.#memory))",
    disposition: "kernel-read",
    why: "The private constructor reacquires the current backing buffer for one synchronous checked helper; no cached view survives memory growth.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.#rustLentKernelDestination::kernel-memory-escape::intrinsicApply( intrinsicWeakMapSet, rustLentKernelDestinationRecords, [ destination, { owner: this, generation: this.#memoryGeneration, memory: this.#memory, pointer: range.pointer, capacity: range.length, label, consumed: false, }, ], )",
    disposition: "rust-lent",
    why: "This module-private WeakMap authenticates one normalized pointer and explicit capacity to the exact kernel Memory generation; the public frozen token exposes no pointer or Memory and is single-use.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#createTestAuthority::kernel-destination-factory-call::this.#rustLentKernelDestination( pointer, capacity, "test kernel destination", )',
    disposition: "rust-lent",
    why: "The module-secret test companion passes its exact pointer and capacity formals directly into the authenticated destination factory.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#createTestAuthority::kernel-destination-factory-call::this.#rustLentKernelDestination( statPointer, WASM_STAT_SIZE, "test host_fstat destination", )',
    disposition: "rust-lent",
    why: "The module-secret fstat companion binds its exact pointer formal to the generated fixed stat capacity before backend work.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#createTestAuthority::kernel-destination-factory-call::this.#rustLentKernelDestination( direntPointer, WASM_DIRENT_SIZE, "test host_readdir dirent destination", )',
    disposition: "rust-lent",
    why: "The module-secret readdir companion binds its exact dirent pointer formal to the generated fixed record capacity before backend work.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#createTestAuthority::kernel-destination-factory-call::this.#rustLentKernelDestination( namePointer, nameLength, "test host_readdir name destination", )',
    disposition: "rust-lent",
    why: "The module-secret readdir companion binds its exact name pointer and capacity formals before backend work.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( bufPtr, bufLen, "host_read destination", )',
    disposition: "rust-lent",
    why: "The host_read Wasm import binds the untouched Rust pointer and capacity formals before invoking any producer.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( bufPtr, bufLen, "host_pread destination", )',
    disposition: "rust-lent",
    why: "The host_pread Wasm import binds the untouched Rust pointer and capacity formals before invoking any positioned producer.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination(ptr, len, 'host_group_memory_read destination')",
    disposition: "rust-lent",
    why: "The raw foreign-memory read import accepts only the untouched Rust slice pointer/capacity, capped at one 64 KiB page. It reads into independent bytes and copies the complete bounded result through the authenticated destination before returning; the resource adapter retains no kernel view.",
  },

  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination(ptr, len, "host_overlay_read destination")',
    disposition: "rust-lent",
    why: "The active journal read import binds its Rust-owned pointer and exact capacity before copying positioned storage bytes into kernel memory.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination(ptr, len, "host_overlay_target_read destination")',
    disposition: "rust-lent",
    why: "The checkpoint or target read import binds its Rust-owned pointer and exact capacity before copying positioned storage bytes into kernel memory.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination(ptr, len, "host_overlay_compaction_read destination")',
    disposition: "rust-lent",
    why: "The compaction source read import binds its Rust-owned pointer and exact capacity before copying positioned storage bytes into kernel memory.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( statPtr, WASM_STAT_SIZE, "host_fstat destination", )',
    disposition: "rust-lent",
    why: "The host_fstat import binds its exact pointer formal to the generated fixed stat capacity before the backend consumes the handle.",
  },
  {
    // The path-based stat imports are gone: the kernel resolves the path and
    // asks for one component relative to a directory handle.
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( statPtr, WASM_STAT_SIZE, "host_fstatat destination", )',
    disposition: "rust-lent",
    why: "The host_fstatat import binds its exact pointer formal to the generated fixed stat capacity before any directory-handle or name resolution runs.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( statsPtr, statsLen, "host_lstat_components stats destination", )',
    disposition: "rust-lent",
    why: "The host_lstat_components import binds its exact pointer and byte-length formals before any directory-handle or name resolution runs; the host writes only whole stat records that fit.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( outcomePtr, HOST_COMPONENT_WALK_OUTCOME_SIZE, "host_lstat_components outcome destination", )',
    disposition: "rust-lent",
    why: "The host_lstat_components import binds its exact outcome pointer formal to the fixed 16-byte outcome capacity before any directory-handle or name resolution runs.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( statfsPtr, WASM_STATFS_SIZE, "host_fstatfs destination", )',
    disposition: "rust-lent",
    why: "The exact-handle host_fstatfs import binds its pointer formal to the generated fixed filesystem-stat capacity before retained-route policy lookup.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( valuePtr, 8, "host_fpathconf destination", )',
    disposition: "rust-lent",
    why: "The host_fpathconf import binds its exact pointer formal to the fixed eight-byte result capacity before backend work.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( bufPtr, bufLen, "host_readlinkat destination", )',
    disposition: "rust-lent",
    why: "The host_readlinkat import binds the untouched Rust pointer and capacity formals before resolving the link, exactly as the path-relative form it replaced.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( bufPtr, bufLen, "host_image_read destination", )',
    disposition: "rust-lent",
    why: "The host_image_read import binds the untouched Rust pointer and capacity formals before the VFS image provider is consulted; the read is bounded by that capacity and never by the image length.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( bufPtr, bufLen, "host_exchange_source_read destination", )',
    disposition: "rust-lent",
    why: "The host_exchange_source_read import binds the untouched Rust pointer and capacity formals before the exchange source cache copies at most that capacity of offered bytes.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination(bufPtr, bufLen, "host_resolved_store_read destination")',
    disposition: "rust-lent",
    why: "The host_resolved_store_read Wasm import binds the untouched Rust pointer and capacity formals before staging at most that capacity of store bytes outside kernel memory and publishing them once.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination(outPtr, outLen, "host_resolve_export_lazy_url destination")',
    disposition: "rust-lent",
    why: "Portable export binds the Rust-owned URL destination before resolving the address and copies only a bounded encoded result.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( direntPtr, WASM_DIRENT_SIZE, "host_readdir dirent destination", )',
    disposition: "rust-lent",
    why: "The host_readdir import authenticates its dirent pointer against the generated fixed record capacity before advancing the iterator.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( namePtr, nameLen, "host_readdir name destination", )',
    disposition: "rust-lent",
    why: "The host_readdir import authenticates its untouched name pointer and capacity formals before advancing the iterator.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( secPtr, 8, "host_clock_gettime seconds destination", )',
    disposition: "rust-lent",
    why: "The clock import binds the seconds pointer formal to its fixed eight-byte result before consulting the clock backend.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( nsecPtr, 8, "host_clock_gettime nanoseconds destination", )',
    disposition: "rust-lent",
    why: "The clock import binds the nanoseconds pointer formal to its fixed eight-byte result before consulting the clock backend.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination(userPtr, 8, "host_task_cpu_time user destination")',
    disposition: "rust-lent",
    why: "The task CPU-time import binds the user-time pointer formal to its fixed eight-byte result before consulting the accounting source.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination(systemPtr, 8, "host_task_cpu_time system destination")',
    disposition: "rust-lent",
    why: "The task CPU-time import binds the system-time pointer formal to its fixed eight-byte result before consulting the accounting source.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( bufPtr, bufLen, "host_getrandom destination", )',
    disposition: "rust-lent",
    why: "The random import authenticates the untouched Rust pointer and capacity before the entropy producer runs.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( bufPtr, bufLen, "host_net_recv destination", )',
    disposition: "rust-lent",
    why: "The network receive import authenticates the untouched Rust pointer and capacity before the network producer runs.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( resultPtr, resultLen, "host_getaddrinfo destination", )',
    disposition: "rust-lent",
    why: "The address lookup import authenticates the untouched result pointer and capacity before the resolver runs.",
  },
  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( dst_ptr, len, "host_proc_read_bytes destination", )',
    disposition: "rust-lent",
    why: "The process-copy import authenticates its untouched kernel destination pointer and capacity before resolving or reading process memory.",
  },


  {
    key: 'host/src/kernel.ts::WasmPosixKernel.#buildImportObject::kernel-destination-factory-call::this.#rustLentKernelDestination( bufPtr, 8, "host_network_interface destination", )',
    disposition: "rust-lent",
    why: "The host_network_interface import binds its pointer formal to a fixed eight-byte capacity, and the single write that follows is an eight-byte buffer assembled from the host-owned address and netmask, each checked to be exactly four bytes.",
  },

  {
    key: "host/src/kernel.ts::WasmPosixKernel.#writeKernelBytes::kernel-write::intrinsicApply( intrinsicUint8ArraySet, this.#getMemoryBuffer(), [exactBytes, range.pointer], )",
    disposition: "rust-lent",
    why: "The raw sink runs only after lossless pointer conversion, explicit Rust-lent capacity/current-memory proof, and an intrinsic producer-length check; it publishes once synchronously.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.constructor::kernel-memory-return::() => this.#memory",
    disposition: "kernel-control",
    why: "This closure is reachable only through the package-private worker WeakMap and returns the current private Memory to that dedicated worker, not to a public caller.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.constructor::scratch-address-contract::testRuntime.instance ?? null",
    disposition: "kernel-control",
    why: "Only the module-secret test constructor can seed a deterministic instance; the resulting frozen test companion exposes no instance, Memory, export namespace, region, or arbitrary target dispatch.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.init::kernel-memory-escape::intrinsicApply( intrinsicWasmInstantiate, WebAssembly, [module, importObject], )",
    disposition: "kernel-control",
    why: "The captured engine intrinsic receives the dedicated memory only through the private env.memory import object and returns one raw instance that is wrapped before publication.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.init::kernel-memory-escape::this.#testEngine.instantiate(module, importObject)",
    disposition: "kernel-control",
    why: "The module-secret deterministic test engine receives the same private import object; this branch is unreachable from a production wrapper and its result is still gated before assignment.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.init::scratch-address-contract::createKernelEntryGatedInstance( rawInstance, this.#kernelEntryGate, )",
    disposition: "kernel-control",
    why: "The raw engine instance is immediately converted to the frozen gate-bound façade before the private instance slot is assigned or any worker can observe it.",
  },
  {
    key: "host/src/kernel.ts::WasmPosixKernel.ioctl::kernel-pointer-export-bypass::fn( fd, request, this.toKernelPtr(scalarArgument), bufLen, 4, )",
    disposition: "kernel-control",
    why: "This exact non-pointer ioctl branch passes a scalar command argument with zero buffer length; pointer ioctl requests use the scratch lease branch above.",
  },
  // Rootfs/tmpfs boot path. `#maybeLoadKernelRootfs` stages host-authored
  // trusted boot config (the NUL-separated foreign mount prefixes) into a
  // kernel-owned scratch region that the kernel's own `kernel_alloc_scratch`
  // allocated, then hands the kernel-authored pointer plus its exact byte
  // length to `kernel_rootfs_set_foreign_prefixes`. Every destination pointer
  // originates from the kernel allocator, every source is trusted boot
  // config, and no guest-controlled pointer or length reaches kernel memory.
  // The remaining calls, and `enableKernelTmpfs`, pass control scalars only.
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::scratch-allocator-call::alloc(encoded.byteLength)",
    disposition: "scratch-core",
    why: "The rootfs boot path allocates a kernel-owned scratch region sized to the NUL-separated foreign-prefix bytes through the kernel's own scratch allocator; the returned pointer is kernel-authored and stays private to this synchronous foreign-prefix publish.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-view::new Uint8Array(memory.buffer, fptrValue, encoded.byteLength)",
    disposition: "kernel-control",
    why: "This fixed-size view over the kernel-allocated scratch pointer stages the host-authored NUL-separated foreign mount prefixes into kernel memory; the pointer is kernel-authored, no guest-controlled pointer or length is involved, and the view is written once and discarded.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-write::new Uint8Array(memory.buffer, fptrValue, encoded.byteLength).set(encoded)",
    disposition: "kernel-control",
    why: "Copies the trusted host-authored foreign-prefix bytes into the kernel-allocated scratch region sized to that exact byte length; the destination is a kernel-authored pointer and the source is trusted boot config, so no guest pointer reaches kernel memory.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-export-direct-use::setNow(rootfsNowSecLo, rootfsNowSecHi, rootfsNowNsec)",
    disposition: "kernel-control",
    why: "kernel_set_rootfs_now receives only host clock control scalars (seconds high/low and nanoseconds); it borrows no kernel-memory pointer.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-export-direct-use::setForeign(fptr, encoded.byteLength)",
    disposition: "kernel-control",
    why: "kernel_rootfs_set_foreign_prefixes reads the trusted NUL-separated mount prefixes from the kernel-authored scratch pointer staged above and its exact byte length; the pointer originates from the kernel's own allocator, not from any guest input.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-export-direct-use::setNosuid(this.#rootfsNosuid ? 1 : 0)",
    disposition: "kernel-control",
    why: "kernel_set_rootfs_nosuid receives a single 0/1 set-ID policy control scalar; it borrows no kernel-memory pointer.",
  },
  {
    key: "host/src/kernel-worker.ts::CentralizedKernelWorker.#maybeLoadKernelRootfs::kernel-export-direct-use::enable(1)",
    disposition: "kernel-control",
    why: "kernel_set_rootfs_enabled receives a single enable control scalar to publish the rootfs as the `/` authority; it borrows no kernel-memory pointer.",
  },
  {
    key: "host/src/kernel-worker.ts::enableKernelTmpfs::kernel-export-direct-use::fn(1)",
    disposition: "kernel-control",
    why: "kernel_set_tmpfs_enabled receives a single enable control scalar that makes the in-kernel tmpfs serve its scratch prefixes; it borrows no kernel-memory pointer.",
  },
];

describe("kernel scratch static contract", () => {
  it("keeps retained getgroups C sources on the exact ABI signature", () => {
    expect(
      kernelExportSignatureFromSnapshot(abiSnapshotSource, "kernel_getgroups"),
    ).toBe("(i32,i32) -> (i32)");
    expect(rustKernelExportParameters(kernelWasmApiSource, "kernel_getgroups"))
      .toHaveLength(2);
    expect(cFunctionArgumentCount(
      legacySyscallImportsSource,
      "kernel_getgroups",
    )).toBe(2);
    expect(cFunctionArgumentCount(
      legacySyscallGlueSource,
      "kernel_getgroups",
    )).toBe(2);
  });

  it("keeps host pointer roles aligned with Rust export parameters", () => {
    for (const exportName of KERNEL_SCRATCH_EXPORT_NAMES) {
      expect(() =>
        assertKernelScratchPointerRoleContract(kernelWasmApiSource, exportName),
      ).not.toThrow();
    }
  });

  it("keeps the reviewed process-exit publication scalar-only", () => {
    expect(kernelExportSignatureFromSnapshot(
      abiSnapshotSource,
      "kernel_publish_process_exit",
    )).toBe("(i32) -> (i32)");
    expect(rustKernelExportParameters(
      kernelWasmApiSource,
      "kernel_publish_process_exit",
    )).toEqual([{ name: "pid", type: "u32" }]);
  });

  it("keeps the reviewed image request classification scalar-only", () => {
    expect(kernelExportSignatureFromSnapshot(
      abiSnapshotSource,
      "kernel_image_request",
    )).toBe("(i32,i64) -> (i32)");
    expect(rustKernelExportParameters(
      kernelWasmApiSource,
      "kernel_image_request",
    )).toEqual([
      { name: "pid", type: "u32" },
      { name: "generation", type: "u64" },
    ]);
  });

  it("keeps the reviewed wake settlement scalar-only", () => {
    expect(kernelExportSignatureFromSnapshot(
      abiSnapshotSource,
      "kernel_settle_wakeup_events",
    )).toBe("() -> (i32)");
    expect(rustKernelExportParameters(
      kernelWasmApiSource,
      "kernel_settle_wakeup_events",
    )).toEqual([]);
  });

  it("keeps the reviewed machine usage report scalar-only", () => {
    expect(kernelExportSignatureFromSnapshot(
      abiSnapshotSource,
      "kernel_set_machine_usage",
    )).toBe("(i64,i64,i32,i32,i32) -> (i32)");
    expect(rustKernelExportParameters(
      kernelWasmApiSource,
      "kernel_set_machine_usage",
    )).toEqual([
      { name: "total_ram", type: "u64" },
      { name: "free_ram", type: "u64" },
      { name: "load_1", type: "u32" },
      { name: "load_5", type: "u32" },
      { name: "load_15", type: "u32" },
    ]);
  });

  it("keeps the reviewed boot CPU count scalar-only", () => {
    expect(kernelExportSignatureFromSnapshot(
      abiSnapshotSource,
      "kernel_set_cpu_count",
    )).toBe("(i32) -> (i32)");
    expect(rustKernelExportParameters(
      kernelWasmApiSource,
      "kernel_set_cpu_count",
    )).toEqual([{ name: "count", type: "u32" }]);
  });

  it("rejects a same-Wasm-signature pointer-pair reorder", () => {
    const original =
      'pub extern "C" fn kernel_send(fd: i32, buf_ptr: *const u8, ' +
      "buf_len: u32, flags: u32) -> i32";
    const reordered =
      'pub extern "C" fn kernel_send(buf_ptr: *const u8, buf_len: u32, ' +
      "fd: i32, flags: u32) -> i32";
    expect(kernelWasmApiSource).toContain(original);
    const mutated = kernelWasmApiSource.replace(original, reordered);
    expect(() =>
      assertKernelScratchPointerRoleContract(mutated, "kernel_send"),
    ).toThrow(/kernel_send Rust\/host pointer-role drift/);
  });

  it("publishes only gated exports and package-private raw authority", () => {
    expect(hostKernelSource).not.toMatch(
      /\bgetMemory\s*\(\s*\)\s*:\s*WebAssembly\.Memory/,
    );
    expect(hostIndexSource).not.toContain("getWasmPosixKernelRuntimeAccess");
    expect(kernelEntryGateSource).toContain(
      'if (typeof value !== "function") continue;',
    );
    expect(kernelEntryGateSource).toContain("createKernelEntryScopedInstance(");
    expect(kernelScratchSource).toContain(
      "const binding = validatedKernelEntryCallable(instance, name);",
    );
    expect(kernelScratchSource).toMatch(
      /snapshot\[name\]\s*=\s*intrinsicObjectFreeze\(\{\s*call:\s*binding\.call as KernelScratchExportFunction,\s*argumentCount:\s*binding\.argumentCount,\s*instance,\s*\}\);/,
    );
    expect(kernelScratchSource).toMatch(
      /const invoke = \(\) => intrinsicApply\(\s*kernelExport\.call,\s*undefined,\s*convertedArgs,\s*\);\s*const result = scope === undefined\s*\? invoke\(\)\s*: invokeKernelEntryScopedOperation\(\s*scope,\s*kernelExport\.instance,\s*invoke,\s*beforeInvoke,\s*\);/,
    );
    expect(hostKernelWorkerSource).not.toContain(
      "rejectReentrantKernelDispatch",
    );
    expect(hostKernelWorkerSource).toContain(
      "this.#runOrDeferChannelKernelEntry(",
    );
    expect(
      formatKernelEntryContextViolations(
        auditKernelEntryContext(hostKernelWorkerSource),
      ),
    ).toEqual([]);
  });

  it("admits only reviewed kernel-memory views, writes, and allocator calls", () => {
    const result = auditWasmMemoryWrites({
      rootDir: repoRoot,
      sourceFiles: repositoryRuntimeSourceFiles(repoRoot),
      ownershipSeeds,
      allowances: auditAllowances,
      kernelExportNames: [...abiKernelExportNames],
      kernelDestinationFactoryDeclarations: [
        "host/src/kernel.ts::WasmPosixKernel.#rustLentKernelDestination",
      ],
      auditWasmAuthorityOrigins: true,
    });
    if (process.env.KANDELO_DEBUG_SCRATCH_AUDIT === "keys") {
      for (const finding of result.violations) {
        console.error(
          `KANDELO_AUDIT_KEY ${finding.file}:${finding.line} ${finding.key}`,
        );
      }
    } else if (process.env.KANDELO_DEBUG_SCRATCH_AUDIT === "1") {
      const violationKinds = Object.fromEntries(
        [...new Set(result.violations.map(({ kind }) => kind))]
          .sort()
          .map((kind) => [
            kind,
            result.violations.filter((finding) => finding.kind === kind).length,
          ]),
      );
      console.error(
        `KANDELO_AUDIT_SUMMARY ${JSON.stringify({
          violations: result.violations.length,
          violationKinds,
          unusedAllowances: result.unusedAllowances.length,
          unresolvedSeeds: result.unresolvedSeeds.length,
          contractErrors: result.contractErrors.length,
        })}`,
      );
      const violationGroups = Object.fromEntries(
        [...new Set(result.violations.map(({ file }) => file))]
          .sort()
          .map((file) => [
            file,
            Object.fromEntries(
              [
                ...new Set(
                  result.violations
                    .filter((finding) => finding.file === file)
                    .map(({ kind }) => kind),
                ),
              ]
                .sort()
                .map((kind) => [
                  kind,
                  result.violations.filter(
                    (finding) => finding.file === file && finding.kind === kind,
                  ).length,
                ]),
            ),
          ]),
      );
      console.error(`KANDELO_AUDIT_GROUPS ${JSON.stringify(violationGroups)}`);
      console.error(
        `KANDELO_AUDIT_UNUSED ${JSON.stringify(
          result.unusedAllowances.map(({ key }) => key),
        )}`,
      );
      console.error(
        JSON.stringify({
          unresolvedSeeds: result.unresolvedSeeds,
          violations: result.violations,
          unusedAllowances: result.unusedAllowances,
          contractErrors: result.contractErrors,
        }),
      );
    }
    expect(formatAuditFailures(result)).toEqual([]);
    // This builds one TypeScript program for every repository runtime source.
    // The native-comparator integration took 205 seconds under load and hit
    // the old 180-second watchdog (job native-snapshot-host-r2-1030-233953-a33e).
    // Keep a finite five-minute watchdog for this full CPU-bound repository
    // audit, preserving every source, ownership classification and assertion.
    // Runtime behavior tests retain their own, separate timeout budgets.
  }, 300_000);

  it("keeps variable-transfer parsing private and allocation-region-bearing", () => {
    const prefixOnlyFixture = kernelExportNamesFromSnapshot(
      JSON.stringify({
        kernel_exports: [{ name: "kernel_read_proc_maps" }],
      }),
    );
    const exactFixture = kernelExportNamesFromSnapshot(
      JSON.stringify({
        kernel_exports: [{ name: "kernel_read" }],
      }),
    );
    expect(prefixOnlyFixture.has("kernel_read")).toBe(false);
    expect(exactFixture.has("kernel_read")).toBe(true);
    expect(() =>
      kernelExportNamesFromSnapshot(
        JSON.stringify({
          kernel_exports: [
            { name: "kernel_setsockopt" },
            { name: "kernel_setsockopt" },
          ],
        }),
      ),
    ).toThrow(/duplicate names/);
    expect(() =>
      kernelExportNamesFromSnapshot(
        JSON.stringify({
          kernel_exports: [{ name: 7 }],
        }),
      ),
    ).toThrow(/has no exact name/);

    for (const obsoleteRawExport of [
      "kernel_read",
      "kernel_write",
      "kernel_pread",
      "kernel_pwrite",
      "kernel_readv",
      "kernel_writev",
      "kernel_preadv",
      "kernel_pwritev",
      "kernel_prepare_write_operation",
      // ABI 44: exports deleted because nothing called them -- not the
      // kernel, not the TypeScript host, not crates/host-native, not any
      // test, script or .mjs harness, and no dynamic export lookup. Listing
      // them here keeps the deletion permanent: a reintroduced name would
      // have to come back in wasm_api.rs, one of the two legacy glue files,
      // or the ABI snapshot, and all four are asserted below.
      //
      // kernel_ipc_shmdt is the one entry with live prefix relatives
      // (kernel_ipc_shmdt_addr, _for_process, _for_task, ...). The \b
      // anchors below stop those from masking the exact obsolete name,
      // because "_" is a word character.
      "kernel_clear_argv",
      "kernel_convert_pipe_to_host",
      "kernel_get_exit_status",
      "kernel_get_fork_exec_path_pid",
      "kernel_get_fork_state",
      "kernel_get_pipe_ofds",
      "kernel_getpgid_direct",
      "kernel_gettimeofday",
      "kernel_ipc_shmdt",
      "kernel_is_fork_child_pid",
      "kernel_is_signal_blocked",
      "kernel_mmap",
      "kernel_mq_is_mqd",
      "kernel_mremap",
      "kernel_posix_timer_interval_fire",
      "kernel_prctl",
      "kernel_rewinddir",
      "kernel_rt_sigtimedwait",
      "kernel_seekdir",
      "kernel_sendfile",
      "kernel_set_fork_exec",
      "kernel_set_fork_fd_action",
      "kernel_telldir",
      "kernel_tgkill",
    ]) {
      expect(kernelWasmApiSource).not.toMatch(
        new RegExp(
          `#\\[unsafe\\(no_mangle\\)\\]\\s*` +
            `pub\\s+extern\\s+\"C\"\\s+fn\\s+${obsoleteRawExport}\\b`,
        ),
      );
      expect(legacySyscallImportsSource).not.toMatch(
        new RegExp(`\\b${obsoleteRawExport}\\b`),
      );
      expect(legacySyscallGlueSource).not.toMatch(
        new RegExp(`\\b${obsoleteRawExport}\\b`),
      );
      // Parse the authoritative export list and compare the complete property
      // value. Prefix-related live exports such as kernel_read_proc_maps must
      // neither trigger a false failure nor suppress an exact obsolete name.
      expect(abiKernelExportNames.has(obsoleteRawExport)).toBe(false);
    }

    // The four vector adapters used to parse a `KernelIovecWire` table out of
    // kernel scratch, so the rule was that each must carry the allocation
    // region alongside the table pointer -- a pointer alone proves only that
    // it lands somewhere in kernel memory, not inside the live allocation.
    //
    // They parse nothing in kernel scratch now. Their `struct iovec *` is
    // `SyscallArgSize::KernelDereferenced`: the host stages no table, and the
    // kernel reads the CALLER's own table through the cross-memory primitives.
    // Passing a `ChannelScratchRegion` would be meaningless, and the property
    // that replaces it is stronger -- they must take a caller GUEST address
    // and the caller's pointer width, and must never be handed kernel scratch.
    for (const helper of [
      "channel_readv",
      "channel_writev",
      "channel_preadv",
      "channel_pwritev",
    ]) {
      expect(kernelWasmApiSource).toMatch(
        new RegExp(
          `fn\\s+${helper}\\s*\\([\\s\\S]*?` +
            `iov_addr:\\s*u64[\\s\\S]*?pointer_width:\\s*u32[\\s\\S]*?\\)\\s*->\\s*i32`,
        ),
      );
      expect(kernelWasmApiSource).not.toMatch(
        new RegExp(
          `fn\\s+${helper}\\s*\\([\\s\\S]*?` +
            `ChannelScratchRegion[\\s\\S]*?\\)\\s*->\\s*i32`,
        ),
      );
      expect(kernelWasmApiSource).toMatch(
        new RegExp(
          `${helper}\\([\\s\\S]*?guest_address!\\(1\\)[\\s\\S]*?` +
            `caller_pointer_width!\\(\\)[\\s\\S]*?\\)`,
        ),
      );
    }
    // The fixed kernel-scratch iovec wire is retired; nothing may parse one.
    expect(kernelWasmApiSource).not.toContain("KernelIovecWire");
    expect(kernelWasmApiSource).not.toContain("checked_kernel_iovec_entries");
    // Total linear-memory size can never stand in for allocation ownership.
    expect(kernelWasmApiSource).not.toContain("current_kernel_memory_bytes");
  });

  it("keeps generated platform and spawn contracts wired into musl", () => {
    expect(platformLimitsHeader).toContain(
      `#define KANDELO_POSIX_ARG_MAX_BYTES ${POSIX_ARG_MAX_BYTES}u`,
    );
    expect(platformLimitsHeader).toContain(
      `#define KANDELO_POSIX_PATH_MAX_BYTES ${POSIX_PATH_MAX_BYTES}u`,
    );
    expect(platformLimitsHeader).toContain(
      `#define KANDELO_POSIX_IOV_MAX ${POSIX_IOV_MAX}u`,
    );
    expect(platformLimitsHeader).toContain(
      `#define KANDELO_PROCESS_STARTUP_MAX_ARGV_COUNT ` +
        `${PROCESS_STARTUP_MAX_ARGV_COUNT}u`,
    );
    expect(platformLimitsHeader).toContain(
      `#define KANDELO_PROCESS_STARTUP_MAX_ENVP_COUNT ` +
        `${PROCESS_STARTUP_MAX_ENVP_COUNT}u`,
    );

    expect(publicLimitsHeader).toContain("#include <bits/kandelo_limits.h>");
    expect(publicLimitsHeader).toContain(
      "#define ARG_MAX KANDELO_POSIX_ARG_MAX_BYTES",
    );
    expect(publicLimitsHeader).toContain(
      "#define PATH_MAX KANDELO_POSIX_PATH_MAX_BYTES",
    );
    expect(publicLimitsHeader).toContain(
      "#define IOV_MAX KANDELO_POSIX_IOV_MAX",
    );
    expect(processLayoutsHeader).toContain(
      `#define KANDELO_SELECT_FD_SETSIZE ${SELECT_FD_SETSIZE}u`,
    );
    expect(processLayoutsHeader).toContain(
      `#define KANDELO_SELECT_FD_SET_BYTES ${SELECT_FD_SET_BYTES}u`,
    );
    // WHY: Vitest checkouts intentionally need not initialize the musl
    // submodule. This tracked compile-time probe is exercised against both
    // installed musl sysroots by the ABI check, so it detects real C layout
    // drift without making an ordinary host test depend on submodule state.
    expect(processNativeLayoutsSource).toContain(
      "_Static_assert(FD_SETSIZE == KANDELO_SELECT_FD_SETSIZE,",
    );
    expect(processNativeLayoutsSource).toContain(
      "_Static_assert(sizeof(fd_set) == KANDELO_SELECT_FD_SET_BYTES,",
    );
    expect(SELECT_FD_SET_BYTES).toBe(SELECT_FD_SETSIZE / 8);

    expect(spawnContractHeader).toContain("#include <bits/kandelo_limits.h>");
    expect(spawnContractHeader).toContain(
      "#define WASM_POSIX_ARG_MAX_BYTES KANDELO_POSIX_ARG_MAX_BYTES",
    );
    expect(spawnContractHeader).toContain(
      "#define WASM_POSIX_PATH_MAX_BYTES KANDELO_POSIX_PATH_MAX_BYTES",
    );
    const exactSpawnWireMacros = [
      ["WASM_POSIX_SYS_SPAWN", HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN],
      ["WASM_POSIX_SPAWN_STRING_OFFSET_BYTES", SPAWN_WIRE_STRING_OFFSET_BYTES],
      ["WASM_POSIX_SPAWN_HEADER_ARGC_OFFSET", SPAWN_WIRE_HEADER_ARGC_OFFSET],
      ["WASM_POSIX_SPAWN_HEADER_ENVC_OFFSET", SPAWN_WIRE_HEADER_ENVC_OFFSET],
      [
        "WASM_POSIX_SPAWN_HEADER_ACTION_COUNT_OFFSET",
        SPAWN_WIRE_HEADER_ACTION_COUNT_OFFSET,
      ],
      [
        "WASM_POSIX_SPAWN_HEADER_ATTR_FLAGS_OFFSET",
        SPAWN_WIRE_HEADER_ATTR_FLAGS_OFFSET,
      ],
      ["WASM_POSIX_SPAWN_HEADER_PGRP_OFFSET", SPAWN_WIRE_HEADER_PGRP_OFFSET],
      ["WASM_POSIX_SPAWN_HEADER_PAD_OFFSET", SPAWN_WIRE_HEADER_PAD_OFFSET],
      [
        "WASM_POSIX_SPAWN_HEADER_SIGDEF_OFFSET",
        SPAWN_WIRE_HEADER_SIGDEF_OFFSET,
      ],
      [
        "WASM_POSIX_SPAWN_HEADER_SIGMASK_OFFSET",
        SPAWN_WIRE_HEADER_SIGMASK_OFFSET,
      ],
      ["WASM_POSIX_SPAWN_ACTION_OP_OFFSET", SPAWN_WIRE_ACTION_OP_OFFSET],
      ["WASM_POSIX_SPAWN_ACTION_FD_OFFSET", SPAWN_WIRE_ACTION_FD_OFFSET],
      ["WASM_POSIX_SPAWN_ACTION_NEWFD_OFFSET", SPAWN_WIRE_ACTION_NEWFD_OFFSET],
      [
        "WASM_POSIX_SPAWN_ACTION_PATH_OFF_OFFSET",
        SPAWN_WIRE_ACTION_PATH_OFF_OFFSET,
      ],
      [
        "WASM_POSIX_SPAWN_ACTION_PATH_LEN_OFFSET",
        SPAWN_WIRE_ACTION_PATH_LEN_OFFSET,
      ],
      ["WASM_POSIX_SPAWN_ACTION_OFLAG_OFFSET", SPAWN_WIRE_ACTION_OFLAG_OFFSET],
      ["WASM_POSIX_SPAWN_ACTION_MODE_OFFSET", SPAWN_WIRE_ACTION_MODE_OFFSET],
      ["WASM_POSIX_SPAWN_OP_OPEN", SPAWN_WIRE_OP_OPEN],
      ["WASM_POSIX_SPAWN_OP_CLOSE", SPAWN_WIRE_OP_CLOSE],
      ["WASM_POSIX_SPAWN_OP_DUP2", SPAWN_WIRE_OP_DUP2],
      ["WASM_POSIX_SPAWN_OP_CHDIR", SPAWN_WIRE_OP_CHDIR],
      ["WASM_POSIX_SPAWN_OP_FCHDIR", SPAWN_WIRE_OP_FCHDIR],
      ["WASM_POSIX_SPAWN_ATTR_RESETIDS", SPAWN_ATTR_RESETIDS],
      ["WASM_POSIX_SPAWN_ATTR_SETPGROUP", SPAWN_ATTR_SETPGROUP],
      ["WASM_POSIX_SPAWN_ATTR_SETSIGDEF", SPAWN_ATTR_SETSIGDEF],
      ["WASM_POSIX_SPAWN_ATTR_SETSIGMASK", SPAWN_ATTR_SETSIGMASK],
      ["WASM_POSIX_SPAWN_ATTR_SETSCHEDPARAM", SPAWN_ATTR_SETSCHEDPARAM],
      ["WASM_POSIX_SPAWN_ATTR_SETSCHEDULER", SPAWN_ATTR_SETSCHEDULER],
      ["WASM_POSIX_SPAWN_ATTR_USEVFORK", SPAWN_ATTR_USEVFORK],
      ["WASM_POSIX_SPAWN_ATTR_SETSID", SPAWN_ATTR_SETSID],
    ] as const;
    for (const [name, value] of exactSpawnWireMacros) {
      expect(spawnContractHeader).toContain(`#define ${name} ${value}u`);
    }
    expect(spawnContractHeader).toContain(
      `#define WASM_POSIX_SPAWN_HEADER_BYTES ${SPAWN_WIRE_HEADER_BYTES}u`,
    );
    expect(spawnContractHeader).toContain(
      `#define WASM_POSIX_SPAWN_ACTION_RECORD_BYTES ${SPAWN_WIRE_ACTION_RECORD_BYTES}u`,
    );
    expect(spawnContractHeader).toContain(
      `#define WASM_POSIX_SPAWN_MAX_ARGV_COUNT ${SPAWN_MAX_ARGV_COUNT}u`,
    );
    expect(spawnContractHeader).toContain(
      `#define WASM_POSIX_SPAWN_MAX_ENVP_COUNT ${SPAWN_MAX_ENVP_COUNT}u`,
    );
    expect(SPAWN_MAX_ARGV_COUNT).toBe(PROCESS_STARTUP_MAX_ARGV_COUNT);
    expect(SPAWN_MAX_ENVP_COUNT).toBe(PROCESS_STARTUP_MAX_ENVP_COUNT);
    expect(spawnContractHeader).toContain(
      `#define WASM_POSIX_SPAWN_MAX_ACTION_COUNT ${SPAWN_MAX_ACTION_COUNT}u`,
    );
    expect(spawnContractHeader).toContain(
      `#define WASM_POSIX_SPAWN_WIRE_MAX_BYTES ${SPAWN_WIRE_MAX_BYTES}u`,
    );

    // WHY: musl compiles generated contracts before overlay headers are
    // installed. The source tree and incremental sysroot installer must both
    // mirror the reserved namespace so a renamed header cannot survive.
    expect(buildMuslSource).toContain(
      'cp "$OVERLAY_DIR/include/limits.h" "$MUSL_DIR/include/limits.h"',
    );
    expect(buildMuslSource).toContain(
      'find "$MUSL_DIR/include/bits" -maxdepth 1 \\\n' +
        "    \\( -type f -o -type l \\) -name 'kandelo_*.h' -delete",
    );
    expect(buildMuslSource).toContain(
      'KANDELO_GENERATED_HEADERS=("$OVERLAY_DIR"/include/bits/kandelo_*.h)',
    );
    expect(buildMuslSource).toContain(
      'cp "${KANDELO_GENERATED_HEADERS[@]}" "$MUSL_DIR/include/bits/"',
    );
    expect(installOverlayHeadersSource).toContain(
      'find "$SYSROOT/include/bits" -maxdepth 1 \\\n' +
        "        \\( -type f -o -type l \\) -name 'kandelo_*.h' -delete",
    );
  });

  it("keeps every requested spawn consumer on authoritative symbols", () => {
    expect(muslSpawnSource).toContain('#include "spawn_contract.h"');
    for (const name of [
      "WASM_POSIX_ARG_MAX_BYTES",
      "WASM_POSIX_PATH_MAX_BYTES",
      "WASM_POSIX_SPAWN_STRING_OFFSET_BYTES",
      "WASM_POSIX_SPAWN_HEADER_BYTES",
      "WASM_POSIX_SPAWN_ACTION_RECORD_BYTES",
      "WASM_POSIX_SPAWN_MAX_ARGV_COUNT",
      "WASM_POSIX_SPAWN_MAX_ENVP_COUNT",
      "WASM_POSIX_SPAWN_MAX_ACTION_COUNT",
      "WASM_POSIX_SPAWN_WIRE_MAX_BYTES",
    ]) {
      expect(muslSpawnSource).toMatch(new RegExp(`\\b${name}\\b`));
    }
    // WHY: accepting a locally redefined copy would let the generated header
    // stay fresh while the compiled C consumer silently follows another value.
    expect(muslSpawnSource).not.toMatch(
      /^\s*#\s*define\s+WASM_POSIX_(?:ARG_MAX|PATH_MAX|SPAWN_)/m,
    );

    expect(kernelSpawnSource).toContain(
      "use wasm_posix_shared::{Errno, platform_limits, spawn_contract};",
    );
    for (const name of [
      "WIRE_HEADER_BYTES",
      "WIRE_ACTION_RECORD_BYTES",
      "MAX_ARGV_COUNT",
      "MAX_ENVP_COUNT",
      "MAX_ACTION_COUNT",
      "POSIX_ARG_MAX_BYTES",
      "POSIX_PATH_MAX_BYTES",
      "WIRE_MAX_BYTES",
    ]) {
      expect(kernelSpawnSource).toMatch(
        new RegExp(`\\bspawn_contract::${name}\\b`),
      );
    }

    // The kernel reads and parses the request itself, so the host keeps only
    // the whole-request bound and must not re-derive the parser's limits.
    expect(hostKernelWorkerSource).toMatch(/\bSPAWN_WIRE_MAX_BYTES\b/);
    for (const name of [
      "SPAWN_MAX_ARGV_COUNT",
      "SPAWN_MAX_ENVP_COUNT",
      "SPAWN_MAX_ACTION_COUNT",
      "SPAWN_WIRE_HEADER_BYTES",
      "SPAWN_WIRE_ACTION_RECORD_BYTES",
    ]) {
      expect(hostKernelWorkerSource).not.toMatch(new RegExp(`\\b${name}\\b`));
    }
  });
});
