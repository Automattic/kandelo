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
  KERNEL_SCRATCH_POINTER_ARGUMENTS,
  type KernelScratchExportName,
} from "../src/kernel/scratch";
import {
  auditWasmMemoryWrites,
  formatAuditFailures,
  repositoryRuntimeSourceFiles,
  type AuditAllowance,
  type OwnershipSeed,
} from "./support/wasm-memory-write-audit";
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
const kernelWasmApiSource = ["wasm_api.rs", "wasm_api/channel_request.rs", "wasm_api/group_place.rs", "wasm_api/guest_call.rs", "wasm_api/machine_request.rs", "wasm_api/program_launch.rs", "wasm_api/run_program.rs"].map((path) =>
  readFileSync(new URL(`../../crates/kernel/src/${path}`, import.meta.url), "utf8")).join("\n");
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
  new URL("../src/kernel/driver.ts", import.meta.url),
  "utf8",
);
const hostKernelSource = readFileSync(
  new URL("../src/kernel/instance.ts", import.meta.url),
  "utf8",
);
const kernelScratchSource = readFileSync(
  new URL("../src/kernel/scratch.ts", import.meta.url),
  "utf8",
);
const kernelEntryGateSource = readFileSync(
  new URL("../src/kernel/entry-gate.ts", import.meta.url),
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
  const hostPointerIndexes = KERNEL_SCRATCH_POINTER_ARGUMENTS[exportName];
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
    declaration: "host/src/direct/direct-workers.ts::DirectKernelPreparation.memory",
    target: "value",
    owner: "kernel",
    form: "memory",
    why: "A direct preparation, and the attachment that extends it, carries the shared kernel linear memory to a process or spare Worker's own kernel instance. Every host access to it there must be reviewed like any other kernel-memory access.",
  },
  {
    declaration: 'host/src/kernel/group-memory-transport.ts::GroupMemoryTransport.#scratch',
    target: 'value', owner: 'kernel', form: 'scratch-region',
    why: 'This private bridge slot accepts only the exact region returned by the allocator ownership validator for its gated kernel generation. Every synchronous call consumes a fresh explicit entry scope.',
  },
  {
    declaration: 'host/src/kernel/group-memory-transport.ts::GroupMemoryEntry.instance',
    target: 'value', owner: 'kernel', form: 'instance',
    why: 'The bridge receives the same lexical entry and scoped kernel instance as KernelWorker helpers. It never retains this per-call instance or sends it into detached effects.',
  },
  {
    declaration: "host/src/kernel/entries.ts::KernelWorkerEntryContext.instance",
    target: "value", owner: "kernel", form: "instance",
    why: "Every part of the kernel worker gets the kernel for one entry through this property.",
  },
  {
    declaration: "host/src/kernel/memory-groups.ts::MemoryGroups.#scratchRegion",
    target: "value", owner: "kernel", form: "scratch-region",
    why: "The kernel worker's main scratch region, as the allocator ownership validator returned it for the gated kernel generation.",
  },
  {
    declaration: "host/src/kernel/instance.ts::KernelInstance.#memory",
    target: "value",
    owner: "kernel",
    form: "memory",
    why: "This private field is the kernel WebAssembly linear memory.",
  },
  {
    declaration: "host/src/kernel/instance.ts::KernelInstance.#instance",
    target: "value",
    owner: "kernel",
    form: "instance",
    why: "This private field is the instantiated kernel module whose exported memory aliases the kernel linear memory.",
  },
  {
    declaration: "host/src/kernel/instance.ts::KernelInstance.#createKernelMemory",
    target: "return",
    owner: "kernel",
    form: "memory",
    why: "This factory creates only the kernel WebAssembly linear memory.",
  },
  {
    declaration:
      "host/src/kernel/driver.ts::KernelDriver.#kernelMemory",
    target: "value",
    owner: "kernel",
    form: "memory",
    why: "This worker field aliases only the dedicated kernel memory.",
  },
  {
    declaration:
      "host/src/kernel/driver.ts::KernelDriver.#kernelInstance",
    target: "value",
    owner: "kernel",
    form: "instance",
    why: "This private field is the exact instantiated kernel module used by worker-side scratch consumers.",
  },
  {
    declaration:
      "host/src/kernel/driver.ts::KernelDriver.#kernelInstanceForEntry",
    target: "return",
    owner: "kernel",
    form: "instance",
    why: "This selector returns the scoped kernel instance for an active entry or the worker's gated kernel instance.",
  },
  {
    declaration:
      "host/src/kernel/driver.ts::KernelDriver.#scratchRegion",
    target: "value",
    owner: "kernel",
    form: "scratch-region",
    why: "This true-private slot may contain only the allocator-authenticated main kernel scratch region; the audit rejects every assignment that does not preserve that exact region provenance.",
  },
  {
    declaration:
      "host/src/kernel/driver.ts::KernelDriver.#tcpScratchRegion",
    target: "value",
    owner: "kernel",
    form: "scratch-region",
    why: "This true-private slot may contain only the allocator-authenticated TCP kernel scratch region; the audit rejects every assignment that does not preserve that exact region provenance.",
  },
  {
    declaration:
      "host/src/program/process-memory.ts::constructProcessMemory",
    target: "return",
    owner: "process-memory",
    form: "memory",
    why: "It makes only the memories of programs, never kernel scratch.",
  },
  {
    declaration: "host/src/kernel/driver.ts::ChannelInfo.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "A syscall channel is stored in its caller process memory.",
  },
  {
    declaration: "host/src/kernel/driver.ts::ProcessRegistration.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "A process registration carries that process's own memory.",
  },
  {
    declaration: "host/src/kernel/driver.ts::ThreadLaunch.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "A thread attachment carries its owning process memory.",
  },
  {
    // Both hosts used to declare their own `ProcessGenerationOwnership`, and
    // this seed named each copy. The interface now lives once in
    // `process-lifecycle.ts`, which both entries import, so one seed covers
    // the Node and browser process generations that previously needed two.
    declaration:
      "host/src/kernel/process-lifecycle.ts::ProcessGenerationOwnership.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "Each process generation, on either host, owns its exact guest process memory.",
  },
  {
    declaration:
      "host/src/program/worker-protocol.ts::CentralizedWorkerInitMessage.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "This worker ingress carries the newly launched process's own linear memory, never kernel scratch.",
  },
  {
    declaration:
      "host/src/program/worker-protocol.ts::CentralizedThreadInitMessage.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "This thread ingress carries the owning process's shared linear memory, never kernel scratch.",
  },
  {
    declaration: "host/src/owner/browser/messages.ts::FbBindMessage.pixels",
    target: "value",
    owner: "framebuffer",
    form: "buffer",
    why: "The browser receives fixed-size display pixels, independent of guest Wasm memory.",
  },
  {
    declaration: "host/src/program/dylink.ts::LoadSharedLibraryOptions.memory",
    target: "value",
    owner: "process-memory",
    form: "memory",
    why: "Dynamic linking writes into the requesting process memory.",
  },
  {
    declaration: "host/src/framebuffer/registry.ts::FbBinding.hostBuffer",
    target: "value",
    owner: "framebuffer",
    form: "view",
    why: "This view is host-owned framebuffer storage, not kernel memory.",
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
  // tests/kernel-sync/fork-core-check.mjs runs the program's side of fork in
  // two threads' instances: scalars only, with addresses in its own array.
  reviewedScalarKernelExportCall("tests/kernel-sync/fork-core-check.mjs::<module>::kernel-export-direct-use::kernel.kernel_create_process()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/fork-core-check.mjs::<module>::kernel-export-direct-use::kernel.kernel_direct_lock_holder()"),
  reviewedScalarKernelExportCall("tests/kernel-sync/fork-core-check.mjs::<module>::kernel-export-direct-use::kernel.kernel_direct_release_owner(101)"),
  reviewedScalarKernelExportCall("tests/kernel-sync/fork-core-check.mjs::<module>::kernel-export-direct-use::kernel.kernel_direct_release_owner(102)"),
  reviewedScalarKernelExportCall("tests/kernel-sync/fork-core-check.mjs::<module>::kernel-export-direct-use::kernel.kernel_direct_release_owner(103)"),
  reviewedScalarKernelExportCall("tests/kernel-sync/fork-core-check.mjs::Thread.constructor::kernel-export-direct-use::k.kernel_fork_core_open(width, BigInt(CHANNEL), 0)"),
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
    key: "host/src/direct/direct-kernel-instance.ts::attachDirectKernel.first::kernel-export-direct-use::(kernel!.kernel_direct_reserve_stack as (small: number) => void)(SMALL_STACK)",
    disposition: "kernel-control",
    why: "Takes 0 or 1 and returns nothing. It traps if the engine's stack has too little room for the kernel, before any lock is taken, and touches one word of kernel memory that Rust owns. No pointer, borrowed range or scratch authority crosses the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateAndAttach::kernel-export-direct-use::(bound.instance.exports.kernel_direct_reserve_stack as (small: number) => void)(SMALL_STACK)",
    disposition: "kernel-control",
    why: "Takes 0 or 1 and returns nothing. It traps if the engine's stack has too little room for the kernel, before any lock is taken, and touches one word of kernel memory that Rust owns. No pointer, borrowed range or scratch authority crosses the call.",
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
    key: "host/src/kernel/driver.ts::KernelDriver.directStats::kernel-export-direct-use::stat(4)",
    disposition: "kernel-control",
    why: "kernel_direct_stat is (i32)->i32: a diagnostic counter selector in, its value out. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel/driver.ts::KernelDriver.directStats::kernel-export-direct-use::stat(5)",
    disposition: "kernel-control",
    why: "kernel_direct_stat is (i32)->i32: a diagnostic counter selector in, its value out. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel/driver.ts::KernelDriver.directStats::kernel-export-direct-use::stat(6)",
    disposition: "kernel-control",
    why: "kernel_direct_stat is (i32)->i32: a diagnostic counter selector in, its value out. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/vfs/root-files.ts::<module>::kernel-export-direct-use::(instance.exports.kernel_resolve_end as (request: number, status: number, retryAfterMs: number) => number)( request, status, retryAfterMs ?? 0xffff_ffff)",
    disposition: "kernel-control", count: 1,
    why: "Host49 kernel_resolve_end takes a Rust-issued request id and an i32 outcome (0 or a negated errno) and how long the source asked to wait; Rust decides what the outcome means for the resource. It returns 0 or an errno; no pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/vfs/root-files.ts::RootFiles.#scheduleStep::kernel-export-direct-use::(instance.exports.kernel_background_step as () => number)()",
    disposition: "kernel-control", count: 1,
    why: "Host49 kernel_background_step takes no arguments and runs one bounded step of Rust-owned background work, returning i32 flags. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel/driver.ts::KernelDriver.#prepareMemoryGroupProgram::kernel-export-direct-use::(bind as CallableFunction)(ownerPid, target, image)",
    disposition: "kernel-control", count: 1,
    why: "kernel_launch_exec_target_bind_image takes three i32 control identities: owner PID, retained source target and retained implementation target. Rust reads the group from its own launch decision for that owner, and validates the same live owner, source digest and implementation admission before binding descriptors. No kernel pointer, byte range or scratch reservation crosses this exact synchronous lexical kernel entry; the return is an i32 status.",
  },
  {
    key: "host/src/kernel/driver.ts::KernelDriver.#detach::kernel-export-direct-use::(this.#kernelInstanceForEntry(entry).exports.kernel_process_detached as (pid: number) => void)(pid)",
    disposition: "kernel-control",
    count: 1,
    why: "kernel_process_detached is (i32)->() inside the deactivating entry: before the registration goes, Rust gives up what one PID shares and drops its syscall history. No kernel pointer, borrowed range or scratch authority crosses it.",
  },
  {
    key: "host/src/kernel/memory-groups.ts::MemoryGroups.ledger::kernel-export-direct-use::pinned()",
    disposition: "kernel-control",
    count: 1,
    why: "kernel_device_pinned_frames is ()->i32; usage inspection reads its one count in the same immediate entry as the storage snapshot. No kernel pointer, borrowed range or scratch authority crosses it.",
  },
  // What the host tells and asks the GPU device about its worker.
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#kgpuWorkerEvent::kernel-export-direct-use::tell(generation, KGPU_HOST_CONTRACT.workerEvent[event])",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#restartKgpuDevice::kernel-export-direct-use::restart()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.kgpuStatus::kernel-export-direct-use::read()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#displayStatusWithinKernelEntry::kernel-export-direct-use::commitCount(crtcId)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#displayStatusWithinKernelEntry::kernel-export-direct-use::lastFrameUs(crtcId)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#displayStatusWithinKernelEntry::kernel-export-direct-use::ownerPid(crtcId)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#displayStatusWithinKernelEntry::kernel-export-direct-use::scanning(crtcId)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#drainDeviceNoticesWithinKernelEntry::kernel-export-direct-use::readBacking()",
  ),
  // kernel_settle is (i32)->i32: it takes the PID whose call was answered, or
  // 0, and returns bits for the host. It accepts no pointer and borrows no
  // kernel memory.
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#settleWithinKernelEntry::kernel-export-direct-use::(kernel_settle as (completing: number) => number)(0)",
  ),
  // The routed peer reset reports only owned pipe IDs, a token and a drain flag.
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
    "apps/browser-demos/test/fixtures/reusable-kernel-export-stack-worker.ts::runProbe::kernel-export-direct-use::exports.kernel_remove_process(pid)",
  ),
  reviewedScalarKernelExportCall(
    "apps/browser-demos/test/fixtures/reusable-kernel-export-stack-worker.ts::runProbe::kernel-export-direct-use::exports.kernel_set_current_tid(pid, pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#notifyHostProcessCrashedWithinKernelEntry::kernel-export-direct-use::failed(pid, hostProcessFailureCode(cause), trap ?? 0)",
  ),
  // Which thread asks, where its channel is in its own memory, and numbers.
  // The kernel reads and writes there with `host_proc_read_bytes` and its peers.
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#afterRequestWithinKernelEntry::kernel-export-direct-use::(exports.kernel_wait_next_timeout_ns as () => bigint)()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.cloneDone::kernel-export-direct-use::done(pid, caller, tid, started ? 1 : 0)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#retireChannelWithinKernelEntry::kernel-export-direct-use::retire(channel.pid, channel.tid, BigInt(channel.channelOffset), generation, reason)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/vfs/root-files.ts::RootFiles.mounted::kernel-export-direct-use::(exports.kernel_rootfs_supports_stat_lease as () => number)()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/vfs/root-files.ts::RootFiles.mounted::kernel-export-direct-use::(exports.kernel_rootfs_format_version as () => number)()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/vfs/root-files.ts::RootFiles.ioMemory::kernel-export-direct-use::(instance.exports.kernel_rootfs_io_used_bytes as () => number)()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/vfs/root-files.ts::RootFiles.ioMemory::kernel-export-direct-use::(instance.exports.kernel_rootfs_io_limit_bytes as () => number)()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/vfs/root-files.ts::RootFiles.sync::kernel-export-direct-use::(instance.exports.kernel_rootfs_sync_persistence as () => number)()",
  ),
  // Same read as the sibling above, from the single-process teardown path
  // added with the Safari/iOS machine-switch fix (PR #1410): a pid in, an
  // exit-status scalar out, so the kernel can skip a process it already
  // marked Exited.
  // Kernel-owned waits (wait_park): no arguments, a relative deadline in
  // nanoseconds (or -1) out.
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#settleWithinKernelEntry::kernel-export-direct-use::(kernel_wait_next_timeout_ns as () => bigint)()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.soundPlayed::kernel-export-direct-use::reconcile()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#removeProcessWithinKernelEntry::kernel-export-direct-use::remove(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.giveBackThreadSlot::kernel-export-direct-use::giveBack(pid, slot, surely ? 1 : 0)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.setInterruptTimer::kernel-export-direct-use::set(pid, BigInt(timedOutPtr), BigInt(vmInterruptPtr), seconds)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.programState::kernel-export-direct-use::read(pid)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.pcmTransport::kernel-export-direct-use::lenFn()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.createProcess::kernel-export-direct-use::(this.#kernelInstanceForEntry(entry).exports.kernel_create_process as () => number)()",
  ),
  // A wait on a group's memory is over: its resource and number, both i64.
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#onGroupMemoryWoken::kernel-export-direct-use::woken(resource, token)",
  ),
  // A thread by pid and number, and why its Worker ended.
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.workerLeft::kernel-export-direct-use::left(pid, tid, cause === undefined ? 0 : hostProcessFailureCode(cause))",
  ),
  // Memory groups by number, and the place of a program in one by pid and image
  // generation. No kernel pointer crosses these.
  reviewedScalarKernelExportCall(
    "host/src/kernel/memory-groups.ts::MemoryGroups.list::kernel-export-direct-use::next(0)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/memory-groups.ts::MemoryGroups.list::kernel-export-direct-use::next(group)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/memory-groups.ts::MemoryGroups.#stop::kernel-export-direct-use::(entry.instance.exports.kernel_memory_groups_stop as () => number)()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/memory-groups.ts::MemoryGroups.releaseGroupPlace::kernel-export-direct-use::release(pid, generation, surely ? 1 : 0)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/memory-groups.ts::MemoryGroups.stopProgram::kernel-export-direct-use::stop(pid, generation)",
  ),
  // An exec request's path and lists are such addresses too.
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.execTargetCancel::kernel-export-direct-use::cancel(ownerPid, target)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.execTargetSize::kernel-export-direct-use::size(ownerPid, target)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/instance.ts::KernelInstance.#publishHostDirectoryRoots::kernel-export-direct-use::setAttributes?.(BigInt(handle), attributes.mode, attributes.uid, attributes.gid)",
  ),
  // A saved computer's exports take a request number and its answer. File bytes cross only the `host_disk_*` imports.
  reviewedScalarKernelExportCall(
    "host/src/vfs/root-files.ts::RootFiles.#lendDisk::kernel-export-direct-use::reply(request, answer)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/vfs/root-files.ts::RootFiles.stopCompacting::kernel-export-direct-use::(instance.exports.kernel_disk_stop as () => number)()",
  ),
  // The image export takes a storage slot and a flag. Its bytes cross only the
  // positioned-storage imports.
  reviewedScalarKernelExportCall(
    "host/src/vfs/root-files.ts::RootFiles.#writeImage::kernel-export-direct-use::write(handle, portable ? 1 : 0)",
  ),
  // What the parts of the kernel worker ask in an entry of theirs. Numbers in,
  // numbers out; the Rust side of each was read.
  // kernel_direct_release_owner is (i32)->i32: the number of a Worker whose
  // descriptors go, and how many went.
  reviewedScalarKernelExportCall(
    "host/src/direct/direct-workers.ts::DirectWorkers.#free::kernel-export-direct-use::release?.(owner)",
  ),
  // kernel_direct_doorbell_addr is ()->i32: where the doorbell word is. Its
  // only reader checks the range and makes the reviewed view of it.
  reviewedScalarKernelExportCall(
    "host/src/direct/direct-workers.ts::DirectWorkers.listen::kernel-export-direct-use::(instance.exports.kernel_direct_doorbell_addr as () => number)()",
  ),
  // kernel_machine_request_end is (i32)->(): the number of a request.
  reviewedScalarKernelExportCall(
    "host/src/kernel/owner-requests.ts::OwnerRequests.end::kernel-export-direct-use::(instance.exports.kernel_machine_request_end as (id: number) => void)(id)",
  ),
  // kernel_exchange_source_answered is ()->().
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::<module>::kernel-export-direct-use::(entry.instance.exports.kernel_exchange_source_answered as () => void)()",
  ),
  // The network session. kernel_session_host is ()->i32, kernel_session_leave
  // ()->(), kernel_session_join and kernel_session_attach are
  // (i32,i32,i32)->i32: the number of a link and two limits, and an errno or a
  // member's number. kernel_session_publish_names is ()->i32: the kernel writes
  // its own file. kernel_link_writable is ()->().
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#changeSessionWithinKernelEntry::kernel-export-direct-use::(exports.kernel_session_host as () => number)()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#changeSessionWithinKernelEntry::kernel-export-direct-use::(exports.kernel_session_leave as () => void)()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#changeSessionWithinKernelEntry::kernel-export-direct-use::connect(link, maxPayload, maxTcpData)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.changeSession::kernel-export-direct-use::(entry.instance.exports.kernel_session_publish_names as () => number)()",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.linkWritable::kernel-export-direct-use::(entry.instance.exports.kernel_link_writable as () => void)()",
  ),
  // Connections and HTTP requests from outside. kernel_net_accept is
  // (i32,i32,i32,i32)->i32: two addresses and ports, and a handle.
  // kernel_net_changed is (i32)->(), a handle. kernel_host_request_start is
  // (i32,i32,i32,i64)->i32: an address, a port and two lengths, and the
  // request's number. kernel_host_request_close is (i32)->i32, that number.
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#acceptWithinKernelEntry::kernel-export-direct-use::accept(port, 0, peer, peerPort)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#networkChanged::kernel-export-direct-use::changed(each)",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.sendHttpRequest::kernel-export-direct-use::start(address, port, description.byteLength, BigInt(body.byteLength))",
  ),
  reviewedScalarKernelExportCall(
    "host/src/kernel/driver.ts::KernelDriver.#endHttpRequestWithinKernelEntry::kernel-export-direct-use::(entry.instance.exports.kernel_host_request_close as (id: number) => number)(id)",
  ),
];

/** Findings that one reason covers, with how often each occurs if not once. */
const reviewed = (
  disposition: AuditAllowance["disposition"], why: string, keys: readonly (string | readonly [string, number])[],
): AuditAllowance[] => keys.map((entry) => {
  const [key, count] = typeof entry === "string" ? [entry, 1] : entry;
  return { key, disposition, why, ...(count === 1 ? {} : { count }) };
});

const auditAllowances: AuditAllowance[] = [
  ...reviewed("kernel-control", "The comparator remembers what each Memory was made as, in a WeakMap keyed by it. It keeps no Memory alive and gives none out.", [
    "host/src/program/process-snapshot-comparator.ts::recordComparisonMemoryShape::kernel-memory-escape::memoryShapes.get(memory)",
    "host/src/program/process-snapshot-comparator.ts::recordComparisonMemoryShape::kernel-memory-escape::memoryShapes.set(memory, shape)",
  ]),
  ...reviewed("kernel-control", "The facade wraps every export once, when it is made; the raw functions stay in the gate.", [
    "host/src/kernel/entry-gate.ts::createKernelEntryGatedInstance::kernel-pointer-export-bypass::Object.entries(raw.exports)",
  ]),
  ...reviewed("scratch-core", "Looks up who made the region, in the WeakMap of this module, and gives out neither its address nor its bytes.", [
    "host/src/kernel/scratch.ts::validateKernelScratchRegionOwnership::scratch-address-contract::region",
  ]),
  ...reviewed("rust-lent", "LentMemory is all that the imports have of the kernel's memory: it checks each range that the kernel names, and only copies.", [
    "host/src/kernel/lent-memory.ts::LentMemory.constructor::kernel-memory-store::this.#memory = memory",
    "host/src/kernel/lent-memory.ts::LentMemory.read::kernel-view::new Uint8Array(this.#memory.buffer)",
    "host/src/kernel/lent-memory.ts::LentMemory.write::kernel-view::new Uint8Array(this.#memory.buffer)",
    "host/src/kernel/lent-memory.ts::LentMemory.write::kernel-write::new Uint8Array(this.#memory.buffer).set(bytes, range.pointer)",
  ]),
  {
    key: "host/src/kernel/process-memory-imports.ts::processMemoryImports::kernel-memory-escape::new WebAssembly.Instance(module, { env: { kernel: kernelMemory, process: memory } })",
    disposition: "rust-lent",
    why: "Only the fixed structurally audited read-only comparator borrows the two existing Memories, after both whole ranges were proved. No start, store, defined memory, external callback, cached Instance or escaping export is admitted.",
  },
  {
    key: "host/src/kernel/process-memory-imports.ts::processMemoryImports::wasm-instance-authority::new WebAssembly.Instance(module, { env: { kernel: kernelMemory, process: memory } })",
    disposition: "rust-lent",
    authorityOwner: "kernel",
    why: "This exact native Instance has read authority over the Rust-lent kernel snapshot and validated process span. It imports both existing memories, exports only comparison, writes nothing, and remains local to this synchronous borrow; native reclamation is measured separately.",
  },
  ...reviewed("kernel-control", "Only a kernel that a test made with the secret of the module has this one frozen function. No package entry point gives it out.", [
    "host/src/kernel/instance.ts::KernelInstance.constructor::kernel-memory-return::this.#buildImportObject(memory)",
    "host/src/kernel/instance.ts::KernelInstance.constructor::kernel-memory-escape::Object.freeze({ buildImportObject: (memory: WebAssembly.Memory) => this.#buildImportObject(memory), } satisfies KernelInstanceTestAuthority)",
    'host/src/kernel/instance.ts::KernelInstance.constructor::kernel-memory-escape::Object.defineProperty(this, "testAuthority", { configurable: false, enumerable: false, writable: false, value: Object.freeze({ buildImportObject: (memory: WebAssembly.Memory) => this.#buildImportObject(memory), } satisfies KernelInstanceTestAuthority), })',
  ]),
  ...reviewed("scratch-core", "Goes only to the function that proves who made the region, and the result of that is what is used.", [
    "host/src/kernel/owner-requests.ts::OwnerRequests.#goOn::scratch-address-contract::scratch",
    "host/src/vfs/root-files.ts::RootFiles.#withBytes::scratch-address-contract::scratch",
    "host/src/vfs/root-files.ts::RootFiles.#writeImage::scratch-address-contract::memory.scratch",
  ]),
  {
    key: "host/src/kernel/instance.ts::KernelInstance.#directLockEntryFailure::kernel-export-direct-use::this.#directLockHolder?.()",
    disposition: "kernel-control",
    why: "kernel_direct_lock_holder is ()->i32, called after taking the kernel lock trapped: it reads the poisoned lock word and returns the dead holder's owner id, which only names the process in the failure message. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel/instance.ts::KernelInstance.init::kernel-export-direct-use::(growGate as () => number | bigint)()",
    disposition: "kernel-control",
    why: "kernel_memory_grow_gate_addr is ()->i32/i64: it returns the address of the kernel-memory grow gate word, kept as a number for process Workers' kernel instantiations. No pointer or scratch authority crosses into the kernel.",
  },
  {
    key: "host/src/kernel/instance.ts::KernelInstance.constructor::kernel-export-direct-use::this.#directPoisonIfHolder?.(owner)",
    disposition: "kernel-control",
    why: "kernel_direct_poison_if_holder is (i32)->i32: a Worker generation id in; after that Worker is gone it poisons the kernel lock if the generation held it, touching only the lock's atomics, and returns 0 or 1. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel/instance.ts::KernelInstance.init::kernel-export-direct-use::enter()",
    disposition: "kernel-control",
    why: "kernel_direct_bkl_enter is ()->(): the kernel Worker takes the kernel lock (recursively) around its own kernel entry. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel/instance.ts::KernelInstance.init::kernel-export-direct-use::exit()",
    disposition: "kernel-control",
    why: "kernel_direct_bkl_exit is ()->(): the kernel Worker releases one level of the kernel lock at the end of its kernel entry. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel/instance.ts::KernelInstance.init::kernel-export-direct-use::owesSettle()",
    disposition: "kernel-control",
    why: "kernel_direct_owes_settle is ()->i32: a boolean, under the kernel lock at the end of the kernel Worker's outermost entry, telling direct entries whether it holds parked requests. No pointer or scratch authority crosses the call.",
  },
  {
    key: "host/src/kernel/instance.ts::KernelInstance.init::kernel-export-direct-use::this.#directLockHolder = lockHolder as () => number",
    disposition: "kernel-control",
    why: "Keeps kernel_direct_lock_holder, a ()->i32 scalar export, for the reviewed call in the constructor's runtime access.",
  },
  {
    key: "host/src/kernel/instance.ts::KernelInstance.init::kernel-export-direct-use::this.#directPoisonIfHolder = poisonIfHolder as (owner: number) => number",
    disposition: "kernel-control",
    why: "Keeps kernel_direct_poison_if_holder, an (i32)->i32 scalar export, for the reviewed call in the constructor's runtime access.",
  },
  ...reviewed("kernel-control", "The audio transport is a range that the kernel lends for as long as the host has it (`pcmTransport`). Its words are read and written with Atomics, at the fixed places of PCM_CONTROL and in the data range the descriptor names.", [
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.constructor::kernel-view-store::this.source = pcmControlWords(original)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.constructor::kernel-view-store::this.sourceRing = pcmDataBytes(original)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.constructor::kernel-view-store::this.target = pcmControlWords(this.transport)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.constructor::kernel-view-store::this.targetRing = pcmDataBytes(this.transport)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.takeProgress::kernel-view-escape::Atomics.and(s, C.flags, ~F.UnderrunActive)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-view-escape::Atomics.and(t, C.flags, ~F.Configuring)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-view-escape::Atomics.and(t, C.flags, ~F.UnderrunActive)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.takeProgress::kernel-view-escape::Atomics.or(s, C.flags, F.FatalError)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.takeProgress::kernel-view-escape::Atomics.or(s, C.flags, hostFlags & F.UnderrunActive)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-view-escape::Atomics.or(t, C.flags, Atomics.load(s, C.flags) & ~F.Configuring)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-view-escape::Atomics.or(t, C.flags, F.Configuring)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.takeProgress::kernel-view-escape::Atomics.store(s, C.underruns, Atomics.load(t, C.underruns))",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-view-escape::Atomics.store(t, C.generation, config.generation)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-view-escape::Atomics.store(t, C.state, config.state)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-view-escape::Atomics.store(t, C.underruns, Atomics.load(s, C.underruns))",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-view-escape::Atomics.store(t, field, Atomics.load(s, field))",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.takeProgress::kernel-write::Atomics.and(s, C.flags, ~F.UnderrunActive)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-write::Atomics.and(t, C.flags, ~F.Configuring)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-write::Atomics.and(t, C.flags, ~F.UnderrunActive)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.takeProgress::kernel-write::Atomics.or(s, C.flags, F.FatalError)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.takeProgress::kernel-write::Atomics.or(s, C.flags, hostFlags & F.UnderrunActive)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-write::Atomics.or(t, C.flags, Atomics.load(s, C.flags) & ~F.Configuring)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-write::Atomics.or(t, C.flags, F.Configuring)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.takeProgress::kernel-write::Atomics.store(s, C.underruns, Atomics.load(t, C.underruns))",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-write::Atomics.store(t, C.generation, config.generation)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-write::Atomics.store(t, C.state, config.state)",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-write::Atomics.store(t, C.underruns, Atomics.load(s, C.underruns))",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-write::Atomics.store(t, field, Atomics.load(s, field))",
    "host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-write::this.targetRing.set(this.sourceRing.subarray(offset, offset + count), offset)",
    ["host/src/audio/browser-pcm-mirror.ts::BrowserPcmMirror.publish::kernel-write::this.targetRing.set(this.sourceRing)", 2],
    "host/src/audio/pcm-transport.ts::markPcmFatalError::kernel-view-escape::Atomics.and(words, PCM_CONTROL.flags, ~PcmTransportFlag.UnderrunActive)",
    "host/src/audio/pcm-transport.ts::markPcmFatalError::kernel-view-escape::Atomics.or(words, PCM_CONTROL.flags, PcmTransportFlag.FatalError)",
    "host/src/audio/pcm-transport.ts::markPcmFatalError::kernel-write::Atomics.and(words, PCM_CONTROL.flags, ~PcmTransportFlag.UnderrunActive)",
    "host/src/audio/pcm-transport.ts::markPcmFatalError::kernel-write::Atomics.or(words, PCM_CONTROL.flags, PcmTransportFlag.FatalError)",
    "host/src/audio/pcm-transport.ts::pcmControlWords::kernel-view-return::return new Int32Array( descriptor.buffer, descriptor.controlOffset, descriptor.controlBytes / Int32Array.BYTES_PER_ELEMENT, );",
    "host/src/audio/pcm-transport.ts::pcmControlWords::kernel-view::new Int32Array( descriptor.buffer, descriptor.controlOffset, descriptor.controlBytes / Int32Array.BYTES_PER_ELEMENT, )",
    "host/src/audio/pcm-transport.ts::pcmDataBytes::kernel-view-return::return new Uint8Array( descriptor.buffer, descriptor.dataOffset, descriptor.dataBytes, );",
    "host/src/audio/pcm-transport.ts::pcmDataBytes::kernel-view::new Uint8Array( descriptor.buffer, descriptor.dataOffset, descriptor.dataBytes, )",
    "host/src/audio/pcm-transport.ts::signalPcmConsumerProgress::kernel-view-escape::Atomics.add(words, PCM_CONTROL.wakeSeq, 1)",
    "host/src/audio/pcm-transport.ts::signalPcmConsumerProgress::kernel-write::Atomics.add(words, PCM_CONTROL.wakeSeq, 1)",
    "host/src/audio/pcm-transport.ts::storeU32::kernel-view-escape::Atomics.store(words, index, value | 0)",
    "host/src/audio/pcm-transport.ts::storeU32::kernel-write::Atomics.store(words, index, value | 0)",
    ["host/src/audio/pcm-transport.ts::writeSeqlockedU64::kernel-view-escape::Atomics.add(words, seqIndex, 1)", 2],
    ["host/src/audio/pcm-transport.ts::writeSeqlockedU64::kernel-write::Atomics.add(words, seqIndex, 1)", 2],
    "host/src/kernel/driver.ts::KernelDriver.pcmTransport::kernel-buffer-escape::Object.freeze({ buffer: memory.buffer as unknown as SharedArrayBuffer, controlOffset: range.pointer, controlBytes: PCM_CONTROL_BYTES, dataOffset: range.pointer + PCM_CONTROL_BYTES, dataBytes: range.length - PCM_CONTROL_BYTES, })",
    "host/src/kernel/driver.ts::KernelDriver.pcmTransport::kernel-buffer-return::descriptor",
    "host/src/kernel/driver.ts::KernelDriver.pcmTransport::kernel-buffer-return::this.#pcmTransportDescriptor",
    "host/src/kernel/driver.ts::KernelDriver.pcmTransport::kernel-buffer-store::descriptor = candidate",
    "host/src/kernel/driver.ts::KernelDriver.pcmTransport::kernel-buffer-store::this.#pcmTransportDescriptor = descriptor",
  ]),
  ...reviewed("kernel-control", "kernel-entry-gate.ts is the only way into the kernel's exports. It keeps what it wraps, and gives out wrappers that take the gate. The manifest reader calls only exports without arguments.", [
    "host/src/kernel/host-adapter-manifest.ts::place::kernel-pointer-export-bypass::value()",
    "host/src/kernel/entry-gate.ts::validatedKernelEntryCallable::kernel-pointer-export-bypass::return { call: instance.exports[name] as Function, argumentCount: raw.length };",
  ]),
  ...reviewed("scratch-core", "kernel-scratch.ts is the checked access to kernel memory. It proves each range against the allocation and the memory's current size before it makes a view, and refuses a view whose lease has ended.", [
    "host/src/kernel/scratch.ts::ActiveKernelScratchLease.#assertUsable::kernel-buffer-escape::this.#lent.assertActive()",
    "host/src/kernel/scratch.ts::ActiveKernelScratchLease.#invokeKernelExport::kernel-pointer-export-bypass::(kernelExport.call as (...args: unknown[]) => unknown)(...converted)",
    "host/src/kernel/scratch.ts::ActiveKernelScratchLease.#invokeKernelExport::kernel-buffer-escape::this.#lent.ownedRange(record.offset, record.length)",
    "host/src/kernel/scratch.ts::ActiveKernelScratchLease.#view::kernel-buffer-escape::this.#lent.currentMemoryBuffer()",
    "host/src/kernel/scratch.ts::ActiveKernelScratchLease.#view::kernel-buffer-escape::this.#lent.ownedRange(offset, length)",
    "host/src/kernel/scratch.ts::ActiveKernelScratchLease.#view::kernel-view-return::return new Uint8Array(this.#lent.currentMemoryBuffer(), range.pointer, range.length);",
    "host/src/kernel/scratch.ts::ActiveKernelScratchLease.#view::kernel-view::new Uint8Array(this.#lent.currentMemoryBuffer(), range.pointer, range.length)",
    "host/src/kernel/scratch.ts::ActiveKernelScratchLease.constructor::kernel-buffer-store::this.#lent = lent",
    "host/src/kernel/scratch.ts::ActiveKernelScratchLease.constructor::kernel-pointer-export-bypass::this.#lent = lent",
    "host/src/kernel/scratch.ts::ActiveKernelScratchLease.copyFrom::kernel-write::this.#view(destinationOffset, count).set(new Uint8Array(source.buffer, source.byteOffset + from, count))",
    "host/src/kernel/scratch.ts::ActiveKernelScratchLease.exportPointer::kernel-buffer-escape::this.#lent.ownedRange(offset, length)",
    "host/src/kernel/scratch.ts::OwnedKernelScratchRegion.constructor::kernel-pointer-export-bypass::this.#kernelExports = kernelExports",
    "host/src/kernel/scratch.ts::OwnedKernelScratchRegion.withLease::kernel-buffer-return::return this.#memory.buffer;",
    "host/src/kernel/scratch.ts::allocateKernelScratchRegion::kernel-pointer-export-bypass::snapshotKernelScratchExports(kernelInstance, memory, label, allocator, allocatorInstance)",
    "host/src/kernel/scratch.ts::checkedRangeEnd::kernel-buffer-escape::Number.isSafeInteger(limit)",
    "host/src/kernel/scratch.ts::checkedRangeEnd::kernel-memory-escape::Number.isSafeInteger(limit)",
    "host/src/kernel/scratch.ts::snapshotKernelScratchExports::kernel-pointer-export-bypass::return Object.freeze(snapshot);",
    "host/src/kernel/scratch.ts::snapshotKernelScratchExports::kernel-pointer-export-bypass::snapshot[name] = Object.freeze({ call: binding.call as KernelScratchExportFunction, argumentCount: binding.argumentCount, instance, })",
    "host/src/kernel/scratch.ts::snapshotKernelScratchExports::kernel-pointer-export-bypass::validatedKernelEntryCallable(instance, name)",
  ]),
  {
    key: "host/src/program/wasm-instance-retention.ts::drainRetainedInstances::kernel-memory-escape::structuredClone(memory.buffer)",
    disposition: "kernel-control",
    why: "A Worker that is about to end makes garbage of one more reference to each shared memory it had, the kernel's among them, so that JavaScriptCore collects them. The clone shares the memory, is dropped at once, and is never read.",
  },
  ...nodeNativeSourceMemoryAllowances,
  // In-thread kernel: direct syscalls in process Workers (direct-entry kernels).
  {
    key: "host/src/kernel/program-launcher.ts::ProgramLauncher.#describe::kernel-memory-escape::host.createWorker(this.#withStartFault(kind, init))",
    disposition: "kernel-control",
    why: "Launches a process Worker. Its init carries the DirectKernelAttachment, with the shared kernel Memory for the Worker's own kernel instance, when direct syscalls are enabled. The guest program receives the syscall trampoline, never the Memory.",
  },
  {
    key: "host/src/kernel/program-launcher.ts::ProgramLauncher.#withStartFault::kernel-memory-return::init",
    disposition: "kernel-control",
    count: 2,
    why: "Returns the init of a process Worker to #prepare unchanged when no test asked for its start to fail.",
  },
  {
    key: "host/src/kernel/program-launcher.ts::ProgramLauncher.#withStartFault::kernel-memory-escape::Object.defineProperty({ ...init }, \"__kandeloTestStartFault\", { enumerable: true, get() { throw new Error(message); }, })",
    disposition: "kernel-control",
    why: "A test-only copy of the start data that throws on structured clone, to inject a Worker start failure. It carries the same DirectKernelAttachment as the real start data and never reaches a Worker, because its clone fails.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::attachDirectKernel::wasm-instance-authority::new WebAssembly.Instance(trampoline(), { h: { first } })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The syscall trampoline (trampoline.wat) defines no memory and imports only the first-call JavaScript entry. Its one-slot table later holds the attached kernel's kernel_direct_syscall export; only the syscall submit module imports its call export, as its direct entry, and the guest program calls that module.",
  },
  {
    key: "host/src/program/syscall-submit.ts::syscallSubmitFunction::wasm-instance-authority::new WebAssembly.Instance(module, { env: { memory }, [SYSCALL_SUBMIT_HOST_MODULE]: hostImports, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The syscall submit module (crates/syscall-submit) imports only the program's own memory and two host functions: the heap safepoint and this Worker's in-thread kernel entry (or a fallback that sends every call to the channel). It is never given kernel memory, and its build check forbids data, tables, globals and a start function, so it owns no state in program memory.",
  },
  {
    key: "host/src/program/fork-resume-generator.ts::GeneratorInstance.constructor::wasm-memory-authority::new WebAssembly.Memory({ initial: WPK_FORK_RESUME_MODULE_INITIAL_PAGES, maximum, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The fork resume generator's own memory: unshared, private to the kernel's one generator Worker and bounded by WPK_FORK_RESUME_MODULE_MAX_PAGES and the resume maps of the programs it holds. Only the generator instance below imports it; the generator Worker copies the resume maps and requested ranges of program bytes in and the generated module bytes out. No kernel or program memory is involved.",
  },
  {
    key: "host/src/program/fork-resume-generator.ts::GeneratorInstance.constructor::wasm-instance-authority::new WebAssembly.Instance(module, { [WPK_FORK_RESUME_MODULE_MEMORY_MODULE]: { [WPK_FORK_RESUME_MODULE_MEMORY_NAME]: this.memory, [WPK_FORK_RESUME_MODULE_IMPORT_READ]: read, }, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The fork resume generator (crates/fork-resume, embedded in the kernel) imports only its private memory above and the program reader; the kernel build check forbids any other import. The reader copies ranges of an indexed program's immutable bytes (a main program's or a loaded side module's, sent to the generator Worker as a copy and never program memory) into the generator's memory. The generator writes generated code there and never sees kernel or program memory.",
  },
  {
    key: "host/src/program/fork-on-demand-resume.ts::resolveContinuationSites::wasm-instance-authority::new WebAssembly.Instance(module, imports)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "Generated resume code for the main program's own saved call sites. It imports only entities that program exports (its memory, globals, tables, tags and function catalog) and the first new slot of the program's site table. On JavaScriptCore it also imports this thread's channel address and the process memory for its retirement checks. Imports from any other module are refused before instantiation, so it receives exactly the program's own memory, never kernel memory.",
  },
  {
    key: "host/src/program/wasm-reader.ts::startReader::wasm-memory-authority::new WebAssembly.Memory({ initial: WASM_READER_INITIAL_PAGES, maximum: WASM_READER_MAX_PAGES })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The Wasm reader's own memory: unshared, private to the one reader object that creates it and bounded by WASM_READER_MAX_PAGES. Only the reader instance below imports it. No kernel or program memory is involved.",
  },
  {
    key: "host/src/program/wasm-reader.ts::startReader::wasm-instance-authority::new WebAssembly.Instance(module, { env: { memory, wr_read: (offset: number, length: number, destination: number): number => { const from = offset >>> 0; const part = file().subarray(from, from + (length >>> 0)); if (part.byteLength !== length >>> 0) return -1; new Uint8Array(memory.buffer).set(part, destination >>> 0); return 0; }, }, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The reader of Wasm files (crates/wasm-artifact, embedded in the kernel) imports only its private memory above and a copy of requested ranges of a program's or library's immutable bytes. It never sees kernel or program memory.",
  },
  {
    key: "host/src/program/retirement-checks.ts::RetirementChecksRewriter.#start::wasm-memory-authority::new WebAssembly.Memory({ initial: RETIREMENT_CHECKS_INITIAL_PAGES, maximum: maximumPages, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The retirement checks rewriter's own memory: unshared, private to the one rewriter object that creates it and bounded by RETIREMENT_CHECKS_MAX_PAGES and the size of the program being rewritten. Only the rewriter instance below imports it; requested ranges of program bytes are copied in and the rewritten module's bytes out. No kernel or program memory is involved.",
  },
  {
    key: "host/src/program/retirement-checks.ts::RetirementChecksRewriter.#start::wasm-instance-authority::new WebAssembly.Instance(this.#module, { env: { memory, rc_read: (offset: number, length: number, destination: number): number => { offset >>>= 0; length >>>= 0; if (offset + length > this.#input.byteLength) return 1; new Uint8Array(memory.buffer, destination >>> 0, length) .set(this.#input.subarray(offset, offset + length)); return 0; }, rc_write: (source: number, length: number): number => { length >>>= 0; if (this.#written + length > this.#output.byteLength) return 1; this.#output.set(new Uint8Array(memory.buffer, source >>> 0, length), this.#written); this.#written += length; return 0; }, }, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The retirement checks rewriter (crates/retirement-checks, embedded in the kernel) imports only its private memory above and two functions over the program's immutable module bytes and the rewritten copy; the kernel build check forbids any other import. It never sees kernel or program memory.",
  },
  {
    key: "host/src/networking/web-gateway.ts::WebGateway.start::wasm-memory-authority::new WebAssembly.Memory({ initial: NET_GATEWAY_INITIAL_PAGES, maximum: NET_GATEWAY_MAX_PAGES, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The network gateway's own memory: unshared, private to the one WebGateway that creates it and bounded by NET_GATEWAY_MAX_PAGES. Only the gateway instance below imports it; bytes of guest connections and web responses are copied in and out. No kernel or program memory is involved.",
  },
  {
    key: "host/src/networking/web-gateway.ts::WebGateway.start::wasm-instance-authority::new WebAssembly.Instance(module, { env })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The network gateway (crates/kandelo-net, embedded in the kernel) imports only its private memory above and functions that start, read and cancel web requests and give random bytes; the kernel build check forbids any other import. It never sees kernel or program memory.",
  },
  {
    key: "host/src/program/fork-on-demand-resume.ts::prepareOnDemandResume::wasm-instance-authority::new WebAssembly.Instance(module, imports)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "Generated resume code is a continuation of the programs' own functions: from each program on the stack (the main program and any loaded on-demand side module) under program.<k>, it imports only entities that program exports (its memory, globals, tables, tags and function catalog), plus this Worker's cursors, depth and leaf under resume, and on JavaScriptCore this thread's channel address and the process memory for its retirement checks. Imports from any other module are refused before instantiation, so it receives exactly the programs' own memory, never kernel memory.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateGuestBridge::kernel-memory-escape::new WebAssembly.Instance(ptrWidth === 8 ? bridge64() : bridge32(), { k: { memory }, p: { memory: guest }, b: { pid: immutable(\"i32\", pid) }, })",
    disposition: "kernel-control",
    why: "The bridge module (bridge32.wat) imports the kernel Memory and this Worker's one wasm32 process Memory and exports only the kernel's host_proc_read_bytes/write_bytes/validate_range imports, each bounds-checked in Wasm against that pid. Its exports go only into the procslots table of this Worker's kernel instance.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateGuestBridge::kernel-memory-escape::new WebAssembly.Instance(groupBridge32(), { k: { memory }, g: { memory: guest.memory }, a: { live: guest.access.live, check: guest.access.check, span: guest.access.span }, b: { pid: immutable(\"i32\", pid), root: immutable(\"i32\", guest.root), maximum: immutable(\"i32\", guest.maximumPages), replica: immutable(\"i32\", guest.replica), serial: immutable(\"i64\", guest.serial), generation: immutable(\"i64\", guest.generation), }, })",
    disposition: "kernel-control",
    why: "The grouped bridge (groupbridge32.wat) imports the kernel Memory, this Worker's group Memory and the SDK access module's live, check and span exports, and exports only the kernel's host_proc_read_bytes/write_bytes/validate_range imports. Each proves the pid, the running image, the kernel range and every guest page's rights in Wasm before it copies, and answers EFAULT otherwise. Its exports go only into the procslots table of this Worker's kernel instance.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateGuestBridge::wasm-instance-authority::new WebAssembly.Instance(ptrWidth === 8 ? bridge64() : bridge32(), { k: { memory }, p: { memory: guest }, b: { pid: immutable(\"i32\", pid) }, })",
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
    key: "host/src/program/syscall-submit.ts::groupedSubmit::wasm-instance-authority::new WebAssembly.Instance(groupSubmitModule(), { a: { load: access.load }, h: binding.guardHostFunctions({ channel: overChannel, exited }), b: { root: i32(root), maximum: i32(maximumPages), replica: i32(replica) }, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The grouped submit module (groupsubmit.wat) defines no memory and imports none, only the SDK access module's translated load, two host functions over the group address space and three constants of this image. Its tables hold the program's own checkpoint and this Worker's in-thread kernel entry, and only its submit export reaches the program.",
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
    key: "host/src/direct/direct-kernel-instance.ts::instantiateAndAttach::kernel-view-escape::Atomics.compareExchange(words, lock, 0, owner)",
    disposition: "kernel-control",
    why: "The boot-area lock word: its address comes from the kernel's KANDELO_DIRECT_BOOT export and is range- and alignment-checked first. The Worker takes and releases this one word to use the boot stack while attaching; the view is local to the attach.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::keepBootArea::kernel-view-escape::Atomics.exchange(words, first, 1)",
    disposition: "kernel-control",
    why: "Test-only fault boundary (KANDELO_TEST_DIRECT_HOLD_BOOT_AREA, host/test/worker-supervisor-boot-area.test.ts): marks in the padding of the boot area that one Worker was held there, so that only the first one is.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::keepBootArea::kernel-write::Atomics.exchange(words, first, 1)",
    disposition: "kernel-control",
    why: "Test-only fault boundary (KANDELO_TEST_DIRECT_HOLD_BOOT_AREA, host/test/worker-supervisor-boot-area.test.ts): marks in the padding of the boot area that one Worker was held there, so that only the first one is.",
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
    key: "host/src/direct/direct-kernel-instance.ts::instantiateKernel.readKernel::kernel-view::new Uint8Array(memory.buffer, start, length)",
    disposition: "rust-lent",
    why: "The host's answer to a lookup in a host directory (host-lookup-imports.ts): copies the name out of the range Rust lent through the import, after a range proof against the current kernel buffer (EFAULT otherwise, never a throw under the kernel lock). The view is local to the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateKernel.writeKernel::kernel-view::new Uint8Array(memory.buffer, start, bytes.length)",
    disposition: "rust-lent",
    why: "The host's answer to a lookup in a host directory (host-lookup-imports.ts): writes the result to the range Rust lent through the import, after a range proof against the current kernel buffer (EFAULT otherwise, never a throw under the kernel lock). The view is local to the call.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::instantiateAndAttach::kernel-write::Atomics.compareExchange(words, lock, 0, owner)",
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
    key: "host/src/direct/direct-kernel-instance.ts::instantiateKernel.writeKernel::kernel-write::new Uint8Array(memory.buffer, start, bytes.length).set(bytes)",
    disposition: "rust-lent",
    why: "The host's answer to a lookup in a host directory (host-lookup-imports.ts): writes the result to the range Rust lent through the import, after a range proof against the current kernel buffer (EFAULT otherwise, never a throw under the kernel lock). The view is local to the call.",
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
    key: "host/src/direct/direct-workers.ts::DirectWorkers.listenAt.listen::kernel-view-escape::Atomics.waitAsync(words, index, seen)",
    disposition: "kernel-read",
    why: "The direct-syscall doorbell word reported by kernel_direct_doorbell_addr, range- and alignment-checked against the kernel buffer. The kernel Worker only loads and waits on it (Atomics.load, Atomics.waitAsync) and never writes; a static address stays valid when the memory grows.",
  },
  {
    key: "host/src/direct/direct-workers.ts::DirectWorkers.listenAt::kernel-view::new Int32Array(memory.buffer)",
    disposition: "kernel-read",
    why: "The direct-syscall doorbell word reported by kernel_direct_doorbell_addr, range- and alignment-checked against the kernel buffer. The kernel Worker only loads and waits on it (Atomics.load, Atomics.waitAsync) and never writes; a static address stays valid when the memory grows.",
  },
  ...reviewed("kernel-control", "DirectWorkers gets the kernel's Memory once there is one, to give it to the Workers that run a kernel instance of their own and to wait at the doorbell. Its uses there are audited.", [
    "host/src/kernel/driver.ts::KernelDriver.constructor::kernel-memory-return::() => this.#kernelMemory",
    "host/src/direct/direct-workers.ts::DirectWorkers.constructor::kernel-memory-store::this.#memory = memory",
  ]),
  {
    key: "host/src/direct/direct-workers.ts::DirectWorkers.preparation::kernel-memory-return::memory",
    disposition: "kernel-control",
    why: "The preparation carries the shared kernel Memory for a Worker's own kernel instance, which runs its program's side of fork and, when direct syscalls are enabled, its eligible syscalls, to a spare Worker or inside a process Worker's attachment (DirectKernelPreparation.memory is seeded as kernel memory, so its uses there are audited).",
  },
  {
    key: "host/src/direct/direct-workers.ts::DirectWorkers.preparation::kernel-memory-escape::kernelIds.get(memory)",
    disposition: "kernel-control",
    why: "The kernel Memory is only a WeakMap key: its identity names the kernel generation (kernelId) so a Worker never attaches an instance it prepared on another kernel memory. Nothing reads or writes the memory there.",
  },
  {
    key: "host/src/direct/direct-workers.ts::DirectWorkers.preparation::kernel-memory-escape::kernelIds.set(memory, kernelId = ++lastKernelId)",
    disposition: "kernel-control",
    why: "The kernel Memory is only a WeakMap key: its identity names the kernel generation (kernelId) so a Worker never attaches an instance it prepared on another kernel memory. Nothing reads or writes the memory there.",
  },
  {
    key: "host/src/direct/direct-workers.ts::DirectWorkers.attachment::kernel-memory-return::preparation",
    disposition: "kernel-control",
    why: "The attachment returned for a process Worker's start data extends the preparation, which carries the shared kernel Memory for that Worker's own kernel instance (DirectKernelPreparation.memory is seeded as kernel memory, so its uses there are audited).",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::preparedKernelMemory::kernel-memory-return::return preparation?.memory;",
    disposition: "kernel-control",
    why: "Returns the kernel Memory this Worker's own direct-kernel preparation already holds, for the Worker entry's drain only. On JavaScriptCore only (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround), a process Worker's drain, once its activation ends, keeps its own kernel Memory referenced until every instance it retained is collected, so the instances unregister from a live memory. drainRetainedInstances holds the reference and clones its buffer to drive a collection (see the structuredClone allowance); nothing reads, writes or posts the memory there.",
  },
  {
    key: "host/src/program/browser/program-worker.ts::<module>::kernel-memory-return::init.direct?.memory",
    disposition: "kernel-control",
    count: 2,
    why: "The process and thread init paths name the attachment's kernel Memory for the drain they pass to the terminal fence. On JavaScriptCore only (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround), a process Worker's drain, once its activation ends, keeps its own kernel Memory referenced until every instance it retained is collected, so the instances unregister from a live memory. drainRetainedInstances holds the reference and clones its buffer to drive a collection (see the structuredClone allowance); nothing reads, writes or posts the memory there.",
  },
  {
    key: "host/src/program/browser/program-worker.ts::<module>::kernel-memory-return::preparedKernelMemory()",
    disposition: "kernel-control",
    why: "A stopped spare names its prepared kernel Memory for the drain its terminal fence runs. On JavaScriptCore only (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround), a process Worker's drain, once its activation ends, keeps its own kernel Memory referenced until every instance it retained is collected, so the instances unregister from a live memory. drainRetainedInstances holds the reference and clones its buffer to drive a collection (see the structuredClone allowance); nothing reads, writes or posts the memory there.",
  },
  {
    key: "host/src/program/browser/program-worker.ts::drainFor::kernel-memory-escape::memories().filter((m): m is WebAssembly.Memory => m !== undefined)",
    disposition: "kernel-control",
    why: "On JavaScriptCore only (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround), a process Worker's drain, once its activation ends, keeps its own kernel Memory referenced until every instance it retained is collected, so the instances unregister from a live memory. drainRetainedInstances holds the reference and clones its buffer to drive a collection (see the structuredClone allowance); nothing reads, writes or posts the memory there.",
  },
  {
    key: "host/src/program/wasm-instance-retention.ts::noteKernelMemoryInstance::kernel-memory-escape::retainedKernelMemories.add(memory)",
    disposition: "kernel-control",
    why: "On JavaScriptCore only (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround), a process Worker records the exact kernel Memory object each of its kernel instances imports, in a module-level set that the drain empties when every instance is collected. The set only keeps the object alive, so an instance never outlives the Memory object a grow reads through it; nothing reads, writes or posts the memory there.",
  },
  {
    key: "host/src/program/wasm-instance-retention.ts::drainRetainedInstances::kernel-buffer-escape::structuredClone(memory.buffer)",
    disposition: "kernel-control",
    why: "On JavaScriptCore only (the JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN workaround), the drain clones the buffer of each Memory the Worker already holds, the kernel Memory among them, and drops the clone at once: the engine charges each new wrapper of a shared buffer with its whole length, which prompts the full collection that collects the retained instances. The clone wraps the same bytes and stays in the Worker; nothing reads, writes, keeps or posts it.",
  },
  {
    key: "host/src/kernel/start-computer.ts::startComputer::kernel-memory-return::kernel.direct.preparation()",
    disposition: "kernel-control",
    why: "The spare-preparation provider: it returns the shared kernel Memory and kernel Module, for a spare Worker to instantiate its own kernel instance before a launch takes it. The adapter only transports it by structured clone; in the Worker only prepareDirectKernel reads it, and the guest program receives the syscall trampoline, never the Memory (program/node/program-worker.ts, program/browser/program-worker.ts).",
  },
  {
    key: "host/src/shared/spare-worker-pool.ts::postSparePreparation::kernel-memory-escape::worker.postMessage(message)",
    disposition: "kernel-control",
    why: "Posts a new spare Worker its DirectPrepareMessage: the shared kernel Memory and kernel Module, for a spare Worker to instantiate its own kernel instance before a launch takes it. The adapter only transports it by structured clone; in the Worker only prepareDirectKernel reads it, and the guest program receives the syscall trampoline, never the Memory (program/node/program-worker.ts, program/browser/program-worker.ts).",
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
    key: "crates/shared-memory-instrument/tests/fixtures/page-cache-node.mjs::<module>::wasm-memory-authority::new WebAssembly.Memory({ initial: 64, maximum: 128, shared: true })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The translator's page-cache oracle owns at most 128 pages of independent test memory in a disposable Node Worker, shared only with its own peer Worker for the pause case. No Rust kernel or persistent browser/audio realm receives its storage; only copied check names and one copied result word leave the Workers.",
  },
  {
    key: "crates/shared-memory-instrument/tests/fixtures/page-cache-node.mjs::instantiate::wasm-instance-authority::WebAssembly.instantiate(await readFile(path), imports)",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The page-cache oracle instantiates only its translated fixture against that Worker-local memory, a test hook and a growth import that throws; exports stay in the disposable Workers and no kernel memory participates.",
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
    why: "The disposable GPU worker allocates the kgpu executor's private nonshared memory, device-side state like the GBM baseline. It runs in its own worker, apart from any kernel Memory, and its 16 MiB ceiling is budgeted in shared/runtime-memory-profile.ts.",
  },
  {
    key: "host/src/kgpu/gpu-worker.ts::startGpuWorker::wasm-instance-authority::WebAssembly.instantiate(bytes, { env: { memory }, ...shell.imports() })",
    disposition: "non-kernel",
    authorityOwner: "framebuffer",
    why: "The kgpu executor instance imports only its own private memory, the WebGL 2 calls and the shell's callbacks. Group memory reaches it only as bytes the shell copies into that memory, and no kernel Memory exists in the GPU worker.",
  },
  {
    key: "host/src/kgpu/gpu-worker.ts::startGpuReplay::wasm-memory-authority::new WebAssembly.Memory({ initial: GPU_EXECUTOR_INITIAL_PAGES, maximum: GPU_EXECUTOR_MAX_PAGES })",
    disposition: "non-kernel",
    authorityOwner: "framebuffer",
    why: "A regression replay (test-only, slice 7 J8) runs a fresh kgpu executor in its own disposable GPU worker with no kernel. Its private nonshared memory has the live executor's 16 MiB ceiling (shared/runtime-memory-profile.ts); no kernel or group Memory exists in that worker.",
  },
  {
    key: "host/src/kgpu/gpu-worker.ts::startGpuReplay::wasm-instance-authority::WebAssembly.instantiate(bytes, { env: { memory }, ...shell.imports() })",
    disposition: "non-kernel",
    authorityOwner: "framebuffer",
    why: "The replay executor instance imports only its own private memory, the WebGL 2 calls and the shell's callbacks, as the live worker's does. Captured group bytes reach it only as copies the shell makes from the replay backing; the instance is dropped with the disposable worker.",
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
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory to wait (Atomics.waitAsync) on two words with aligned, range-checked indexes: the lock word, which kernel_direct_bkl_addr reports, and the boot area's word. From JavaScript it writes only the latter, to give the area back for a Worker that has ended, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::kernel-memory-store::env[imp.name] = memory",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory to wait (Atomics.waitAsync) on two words with aligned, range-checked indexes: the lock word, which kernel_direct_bkl_addr reports, and the boot area's word. From JavaScript it writes only the latter, to give the area back for a Worker that has ended, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::kernel-memory-store::this.#memory = memory",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory to wait (Atomics.waitAsync) on two words with aligned, range-checked indexes: the lock word, which kernel_direct_bkl_addr reports, and the boot area's word. From JavaScript it writes only the latter, to give the area back for a Worker that has ended, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::wasm-instance-authority::new WebAssembly.Instance(module, { env })",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory to wait (Atomics.waitAsync) on two words with aligned, range-checked indexes: the lock word, which kernel_direct_bkl_addr reports, and the boot area's word. From JavaScript it writes only the latter, to give the area back for a Worker that has ended, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.giveBootAreaBack::kernel-view-escape::Atomics.compareExchange(words, this.#bootIndex, owner, 0)",
    disposition: "kernel-control",
    why: "The boot area's lock word: its address comes from the kernel's KANDELO_DIRECT_BOOT export and is range- and alignment-checked in the constructor. The Worker supervisor sets it free only if it still names a Worker that has ended; the view is local to the call.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.giveBootAreaBack::kernel-view::new Int32Array(this.#memory.buffer)",
    disposition: "kernel-control",
    why: "The boot area's lock word: its address comes from the kernel's KANDELO_DIRECT_BOOT export and is range- and alignment-checked in the constructor. The Worker supervisor sets it free only if it still names a Worker that has ended; the view is local to the call.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.giveBootAreaBack::kernel-write::Atomics.compareExchange(words, this.#bootIndex, owner, 0)",
    disposition: "kernel-control",
    why: "The boot area's lock word: its address comes from the kernel's KANDELO_DIRECT_BOOT export and is range- and alignment-checked in the constructor. The Worker supervisor sets it free only if it still names a Worker that has ended; the view is local to the call.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.#changes::kernel-view-escape::Atomics.waitAsync(new Int32Array(this.#memory.buffer), index, value)",
    disposition: "kernel-read",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory to wait (Atomics.waitAsync) on two words with aligned, range-checked indexes: the lock word, which kernel_direct_bkl_addr reports, and the boot area's word. From JavaScript it writes only the latter, to give the area back for a Worker that has ended, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.#changes::kernel-view::new Int32Array(this.#memory.buffer)",
    disposition: "kernel-read",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory to wait (Atomics.waitAsync) on two words with aligned, range-checked indexes: the lock word, which kernel_direct_bkl_addr reports, and the boot area's word. From JavaScript it writes only the latter, to give the area back for a Worker that has ended, and no guest receives the instance or the Memory.",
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
    key: "host/src/kernel/instance.ts::KernelInstance.constructor::kernel-memory-escape::kernelInstanceRuntimeAccess.set(this, { gate: this.#kernelEntryGate, instance: () => this.#instance, memory: () => this.#memory, groupMemory: (resource: bigint) => this.#groupMemoryResources.memory(resource), onGroupMemoryDropped: (listener: (resource: bigint, bytes: number) => void) => { this.#groupMemoryDropped = listener; }, module: () => this.#module, directTls: () => this.#directTls, directGrowGate: () => this.#directGrowGate, directImports: () => this.#directImports, setDirectSettle: (settle: () => void) => { this.#directSettle = settle; }, directPoisonIfHolder: (owner: number) => this.#directPoisonIfHolder?.(owner) === 1, setDirectLockHolderName: (name: (owner: number) => string | undefined) => { this.#directLockHolderName = name; }, })",
    disposition: "kernel-control",
    why: "The package-private WeakMap grants only the dedicated worker access to this wrapper's exact gate, gated instance, and memory, plus group backings by the resource Rust issued (never kernel memory) for the worker's own device adapters, and a listener that hears which resource Rust dropped; none is exported from the public package surface. For direct syscalls it also grants the kernel Module, TLS layout, kernel-memory grow-gate address and import list a process Worker's own kernel instance needs, plus raw lock-poison and lock-holder reads and a lock-change wait that touch only the kernel lock's atomics.",
  },
  {
    key: "host/src/kernel/supervised-worker-adapter.ts::SupervisedWorkerAdapter.#sendPreparation::kernel-memory-escape::this.#port.postMessage({ type: \"prepare\", preparation })",
    disposition: "kernel-control",
    why: "The kernel Worker's adapter for Workers the Worker supervisor owns (host/src/kernel/supervised-worker-adapter.ts). It transports a process or thread init, or the spare preparation (the shared kernel Memory and Module, for a spare to instantiate its own kernel instance), to the supervisor by structured clone, where the supervisor's ordinary Worker adapter hands it on to the Worker exactly as the kernel Worker's adapter did before (program/node/program-worker.ts, program/browser/program-worker.ts). The guest program receives the syscall trampoline, never the Memory.",
  },
  {
    key: "host/src/kernel/thread-workers.ts::ThreadWorkers.#start::kernel-memory-escape::host.createWorker(init)",
    disposition: "kernel-control",
    why: "The one launcher of pthread Workers for both hosts. Its init may carry the in-thread kernel's shared Memory (DirectWorkers.attachment), and host.createWorker is the entry's supervised adapter, reviewed above. The guest program receives the syscall trampoline, never the Memory.",
  },
  {
    key: "host/src/kernel/supervised-worker-adapter.ts::SupervisedWorkerAdapter.setSparePreparation::kernel-memory-store::this.#preparation = preparation",
    disposition: "kernel-control",
    why: "The kernel Worker's adapter for Workers the Worker supervisor owns (host/src/kernel/supervised-worker-adapter.ts). It transports a process or thread init, or the spare preparation (the shared kernel Memory and Module, for a spare to instantiate its own kernel instance), to the supervisor by structured clone, where the supervisor's ordinary Worker adapter hands it on to the Worker exactly as the kernel Worker's adapter did before (program/node/program-worker.ts, program/browser/program-worker.ts). The guest program receives the syscall trampoline, never the Memory.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::attachDirectKernel::kernel-pointer-export-bypass::(exports[`kernel_fork_core_${name}`] as (...values: (number | bigint)[]) => number | bigint)(...values)",
    disposition: "kernel-control",
    why: "The one place a program's Worker calls the kernel's side of fork (crates/kernel/src/wasm_api/fork_core.rs), whose names ForkCoreCall lists. Its arguments are scalars: numbers of modules, tables, records and steps, and addresses in the program's own memory, which Rust reaches only through this process's bounds-checked bridge. It takes no kernel address, and Rust owns the state, which belongs to this thread.",
  },
  {
    key: "host/src/direct/script-bridge.ts::scriptGuestBridge.copy::kernel-view::new Uint8Array(kernel.buffer, at, run.count)",
    disposition: "kernel-control",
    why: "bridge32.wat's copy for an engine without multi-memory. The kernel, on this thread and with its own buffer, asks for it by host_proc_read_bytes/write_bytes; the whole kernel range, this pid and the whole guest range are checked before the first byte moves. The view never leaves the function.",
  },
  {
    key: "host/src/direct/script-bridge.ts::scriptGuestBridge.copy::kernel-write::ours.set(theirs)",
    disposition: "kernel-control",
    why: "host_proc_read_bytes in an engine without multi-memory: it fills the buffer that the kernel gave for it, in the range checked above, as memory.copy does in bridge32.wat.",
  },
  {
    key: "host/src/direct/direct-kernel-instance.ts::copyKernelBytes::kernel-view::new Uint8Array(memory.buffer, start, bytes)",
    disposition: "kernel-read",
    why: "A bounds-checked copy, taken at once, of the report and the constant texts whose addresses the kernel's side of fork gave this thread: at most 40 bytes, or a text's own length. The view never leaves the function and nothing writes through it.",
  },
  {
    key: "tests/kernel-sync/fork-core-check.mjs::Thread.constructor::kernel-pointer-export-bypass::Object.assign(this, { k, kmem, guest, width, tables: new Map(), states: new Map() })",
    disposition: "kernel-control",
    why: "In-thread kernel check of the program's side of fork under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script, as process Workers do, with an array as the program's memory; no Kandelo runtime, guest program or persistent state is involved.",
  },
  {
    key: "tests/kernel-sync/fork-core-check.mjs::Thread.constructor::kernel-pointer-export-bypass::selfAttach(k, kmem, pid, owner)",
    disposition: "kernel-control",
    why: "In-thread kernel check of the program's side of fork under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script, as process Workers do, with an array as the program's memory; no Kandelo runtime, guest program or persistent state is involved.",
  },
  {
    key: "tests/kernel-sync/fork-core-check.mjs::<module>::kernel-memory-escape::new WebAssembly.Instance(kmod, stubImports(sigs, kmem))",
    disposition: "kernel-control",
    why: "In-thread kernel check of the program's side of fork under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script, as process Workers do, with an array as the program's memory; no Kandelo runtime, guest program or persistent state is involved.",
  },
  {
    key: "tests/kernel-sync/fork-core-check.mjs::<module>::kernel-memory-store::kmem = kernelMemory(sigs)",
    disposition: "kernel-control",
    why: "In-thread kernel check of the program's side of fork under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script, as process Workers do, with an array as the program's memory; no Kandelo runtime, guest program or persistent state is involved.",
  },
  {
    key: "tests/kernel-sync/fork-core-check.mjs::<module>::wasm-instance-authority::new WebAssembly.Instance(kmod, stubImports(sigs, kmem))",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "In-thread kernel check of the program's side of fork under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script, as process Workers do, with an array as the program's memory; no Kandelo runtime, guest program or persistent state is involved.",
  },
  {
    key: "tests/kernel-sync/fork-core-check.mjs::Thread.constructor::kernel-memory-escape::new WebAssembly.Instance(kmod, stubImports(sigs, kmem, imports))",
    disposition: "kernel-control",
    why: "In-thread kernel check of the program's side of fork under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script, as process Workers do, with an array as the program's memory; no Kandelo runtime, guest program or persistent state is involved.",
  },
  {
    key: "tests/kernel-sync/fork-core-check.mjs::Thread.constructor::kernel-memory-escape::Object.assign(this, { k, kmem, guest, width, tables: new Map(), states: new Map() })",
    disposition: "kernel-control",
    why: "In-thread kernel check of the program's side of fork under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script, as process Workers do, with an array as the program's memory; no Kandelo runtime, guest program or persistent state is involved.",
  },
  {
    key: "tests/kernel-sync/fork-core-check.mjs::Thread.constructor::wasm-instance-authority::new WebAssembly.Instance(kmod, stubImports(sigs, kmem, imports))",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "In-thread kernel check of the program's side of fork under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script, as process Workers do, with an array as the program's memory; no Kandelo runtime, guest program or persistent state is involved.",
  },
  {
    key: "tests/kernel-sync/wasm-types.mjs::guestCopies.copy::kernel-view-escape::act(new Uint8Array(kmem.buffer), Number(at))",
    disposition: "kernel-control",
    why: "In-thread kernel check of the program's side of fork under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script, as process Workers do, with an array as the program's memory; no Kandelo runtime, guest program or persistent state is involved.",
  },
  {
    key: "tests/kernel-sync/wasm-types.mjs::guestCopies.copy::kernel-view::new Uint8Array(kmem.buffer)",
    disposition: "kernel-control",
    why: "In-thread kernel check of the program's side of fork under tests/kernel-sync/, run by the cargo-workspace CI suite against a freshly built direct-entry kernel. It creates its own kernel memory and kernel instances in a standalone Node script, as process Workers do, with an array as the program's memory; no Kandelo runtime, guest program or persistent state is involved.",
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
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory to wait (Atomics.waitAsync) on two words with aligned, range-checked indexes: the lock word, which kernel_direct_bkl_addr reports, and the boot area's word. From JavaScript it writes only the latter, to give the area back for a Worker that has ended, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::kernel-export-direct-use::this.#holder = kernel.kernel_direct_lock_holder as () => number",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory to wait (Atomics.waitAsync) on two words with aligned, range-checked indexes: the lock word, which kernel_direct_bkl_addr reports, and the boot area's word. From JavaScript it writes only the latter, to give the area back for a Worker that has ended, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::kernel-export-direct-use::this.#poisonIfHolder = kernel.kernel_direct_poison_if_holder as (owner: number) => number",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory to wait (Atomics.waitAsync) on two words with aligned, range-checked indexes: the lock word, which kernel_direct_bkl_addr reports, and the boot area's word. From JavaScript it writes only the latter, to give the area back for a Worker that has ended, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.constructor::kernel-export-direct-use::this.#prepareWait = kernel.kernel_direct_bkl_prepare_wait as () => number",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory to wait (Atomics.waitAsync) on two words with aligned, range-checked indexes: the lock word, which kernel_direct_bkl_addr reports, and the boot area's word. From JavaScript it writes only the latter, to give the area back for a Worker that has ended, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.holder::kernel-export-direct-use::this.#holder()",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory to wait (Atomics.waitAsync) on two words with aligned, range-checked indexes: the lock word, which kernel_direct_bkl_addr reports, and the boot area's word. From JavaScript it writes only the latter, to give the area back for a Worker that has ended, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.poisonIfHolder::kernel-export-direct-use::this.#poisonIfHolder(owner)",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory to wait (Atomics.waitAsync) on two words with aligned, range-checked indexes: the lock word, which kernel_direct_bkl_addr reports, and the boot area's word. From JavaScript it writes only the latter, to give the area back for a Worker that has ended, and no guest receives the instance or the Memory.",
  },
  {
    key: "host/src/direct/direct-lock-observer.ts::DirectLockObserver.waitUntilNotHeldBy::kernel-export-direct-use::this.#prepareWait()",
    disposition: "kernel-control",
    why: "The Worker supervisor's lock observer (host/src/direct/direct-lock-observer.ts): a kernel instance on the shared kernel memory that never attaches and never takes the kernel lock. Its imports stub every host function, its __stack_pointer points at the kernel's own observer stack, and it calls only kernel_direct_lock_holder, kernel_direct_poison_if_holder and kernel_direct_bkl_prepare_wait, which take and return scalars and touch only the lock's atomics. It keeps the Memory to wait (Atomics.waitAsync) on two words with aligned, range-checked indexes: the lock word, which kernel_direct_bkl_addr reports, and the boot area's word. From JavaScript it writes only the latter, to give the area back for a Worker that has ended, and no guest receives the instance or the Memory.",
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
    key: "tests/kernel-sync/wasm-types.mjs::selfAttach::kernel-view-escape::Atomics.compareExchange(words, boot >>> 2, 0, owner)",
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
    key: "tests/kernel-sync/wasm-types.mjs::selfAttach::kernel-write::Atomics.compareExchange(words, boot >>> 2, 0, owner)",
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
    key: "host/src/kernel/instance.ts::KernelInstance.#createKernelMemory::kernel-memory-return::return memory;",
    disposition: "kernel-control",
    why: "The private factory returns its newly constructed kernel Memory after recording scalar actual-constructor metadata; it exposes no new public authority.",
  },
  {
    key: "host/src/program/process-memory-views.ts::<module>::wasm-authority-escape::WebAssembly.Memory.prototype",
    disposition: "kernel-read",
    why: "Module initialization captures only the native buffer getter to authenticate caller process Memory. It retains no Memory instance or buffer; explicit grouped roots take the virtual path and cannot masquerade as native buffer objects.",
  },
  {
    key: "host/src/program/process-atomic-word.ts::<module>::wasm-authority-escape::WebAssembly.Memory.prototype",
    disposition: "kernel-read",
    why: "The Worker-local atomic accessor captures only the native buffer getter to authenticate each ordinary process Memory before constructing one fresh word view. The capture retains no Memory instance or buffer; grouped roots use checked virtual operations and cannot enter the native branch as fabricated Memory values.",
  },
  {
    key: "host/src/program/process-memory-descriptor.ts::<module>::wasm-authority-escape::WebAssembly.Memory.prototype",
    disposition: "kernel-control",
    why: "The Worker-only descriptor codec captures the intrinsic buffer getter to reject fabricated Memory values before binding exact admitted backing/root/scratch identities. This prototype capture retains no Memory instance or buffer and grants no group admission or retirement authority.",
  },

  {
    key: "host/src/program/process-snapshot-comparator.ts::lookupComparisonMemoryShape::kernel-memory-escape::memoryShapes.get(memory)",
    disposition: "kernel-read",
    why: "The private WeakMap lookup returns only frozen scalar constructor metadata; the Memory is a weak key and never enters a value or compiled-module cache.",
  },
  {
    key: 'host/src/program/process-memory.ts::constructProcessMemory::wasm-memory-authority::new WebAssembly.Memory(request.ptrWidth === 8 ? { initial: BigInt(request.initialPages), maximum: BigInt(request.maximumPages), shared: true, address: "i64", } as unknown as WebAssembly.MemoryDescriptor : { initial: request.initialPages, maximum: request.maximumPages, shared: true, })',
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This self-contained constructor makes only the memories of programs, in the kernel Worker or in a Worker made only for that. It has no kernel imports or kernel memory.",
  },
  ...reviewedScalarKernelExportCalls,
  {
    key: "host/src/kernel/entry-gate.ts::makeFacade::wasm-authority-escape::WebAssembly.Instance.prototype",
    disposition: "kernel-control",
    why: "The frozen façade has the Instance prototype so that `instanceof` holds, but it is a plain object: only the gate's private WeakMaps authorize it.",
  },
  {
    key: "packages/registry/spidermonkey/node-compat/adapter.js::evalScriptAsFunction::dynamic-code-contract::(0, eval)(source + '\\n//# sourceURL=' + filename)",
    disposition: "non-kernel",
    why: "The SpiderMonkey Node-compat adapter intentionally evaluates package JavaScript as its documented script-loader boundary; it is outside the kernel worker and receives no kernel WebAssembly authority.",
  },
  {
    key: "host/src/program/shared-wasm-memory-growth.ts::synchronizeReceivedSharedWasmMemory::kernel-memory-escape::(memory as unknown as AddressedMemory).grow(zeroPages)",
    disposition: "kernel-control",
    why: "Grows a memory that a Worker just received, the kernel's or a process's, by zero pages, which makes the engine refresh its size. It adds no memory, returns nothing and reads or writes no byte.",
  },
  {
    key: "tests/runtime-workarounds/V8-SHARED-MEMORY-GROW-MISSED-ON-RECEIPT/repro/repro.mjs::<module>::dynamic-code-contract::(0, eval)(web)",
    disposition: "non-kernel",
    why: "The standalone Node reproduction defines the web Worker API it needs, here and in its workers. It contains no Kandelo code and has no kernel memory.",
  },
  {
    key: "tests/runtime-workarounds/V8-SHARED-MEMORY-GROW-MISSED-ON-RECEIPT/repro/repro.mjs::<module>::dynamic-code-contract::(0, eval)(script)",
    disposition: "non-kernel",
    why: "The standalone Node reproduction runs the script of the page next to it, so that both are one reproduction. It contains no Kandelo code and has no kernel memory.",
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
    key: "apps/browser-demos/test/fixtures/reusable-kernel-export-stack-worker.ts::runProbe::wasm-instance-authority::WebAssembly.instantiate(module, imports)",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "This exact dedicated test-worker site is injected through the module-secret kernel harness and retains the raw instance only long enough to verify returning kernel exports restore the Wasm shadow stack; production still publishes only the gated facade.",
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
    key: "images/vfs/lib/kandelo-image-fs.ts::KandeloImageFs.create::wasm-instance-authority::new WebAssembly.Instance( new WebAssembly.Module( moduleBytes.buffer.slice( moduleBytes.byteOffset, moduleBytes.byteOffset + moduleBytes.byteLength, ) as ArrayBuffer, ), )",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The image-builder bridge instantiates `kandelo_image_module32.wasm`, a no_std module whose import object is ABSENT -- the second argument is not passed at all, so it declares no imports and receives none. It owns its own linear memory, holds the image tree being BUILT, and is addressed only through its `sm_*` exports; it runs in whatever context builds an image (a build script, a test, or a browser page) and reaches neither kernel memory nor any guest's. The bytes it instantiates come from `installModuleBytes`, which exists because the browser cannot read the module off disk the way Node can.",
  },
  {
    key: 'images/vfs/lib/kandelo-image-fs.ts::KandeloImageFs.instantiatePositioned::wasm-instance-authority::new WebAssembly.Instance(module, { env })',
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The positioned image composer checks exactly six byte-transport imports, owns its private nonshared module memory, and lends bounded windows to a token-bound target. It cannot access a running kernel instance; Rust owns format construction and verification.",
  },
  {
    key: "host/src/program/dylink.ts::instantiateSharedLibrarySteps.link::wasm-instance-authority::new WebAssembly.Instance(created, instanceImports)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "Instantiates a user process's dynamically linked shared library with that activation's wrapped process imports. The optional synchronous wrapper binds stack capture to the owning module; the instantiation never receives kernel memory.",
  },
  {
    key: "host/src/program/fork-anyref-transit.ts::ForkAnyrefTransitTable.constructor::wasm-instance-authority::new WebAssembly.Instance(compileProviderModule())",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The fork transit provider has no imports or linear memory and owns only the process worker's temporary externref table.",
  },
  {
    key: "host/src/program/memory-fill.ts::fillerFor::wasm-instance-authority::new WebAssembly.Instance(module, { m: { m: memory } })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This stateless helper imports one shared wasm32 process or group memory that its caller already holds and exports a single memory.fill function. Its module is a fixed byte array checked against its source text by memory-fill.test.ts: no start function, data, table, globals, growth or callbacks. The kernel's memory64 Memory cannot satisfy the wasm32 import, so linking fails and the caller keeps its typed-array fill. It creates no Memory and owns no lifecycle: the function is cached in a WeakMap keyed by the Memory, so it is released with that Memory. Callers do their own bounds checks first.",
  },
  {
    key: "host/src/kernel/group-memory-resources.ts::GroupMemoryResources.create::wasm-instance-authority::new WebAssembly.Instance(scanModule ??= new WebAssembly.Module(GROUP_MEMORY_SCAN_BYTES), { env: { memory } })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "This stateless kernel scanner imports only the exact Rust-issued foreign group backing. The generator permits integer control flow and seq-cst atomic loads, rejecting writes, growth, callbacks, start/data initialization and instance state access. It creates no Memory or lifecycle owner. The resource holder keeps its function until Rust requests that exact resource's disposal; the shared compiled module retains no backing. Rust still validates entries and owns publication, custody and reclamation. No main-thread or persistent realm receives this binding.",
  },
  {
    key: "host/src/kernel/group-memory-resources.ts::GroupMemoryResources.create::wasm-memory-authority::new IntrinsicGroupMemory({ initial, maximum, shared: true })",
    disposition: "non-kernel",
    authorityOwner: "shared-memory",
    why: "The disposable kernel Worker constructs the exact foreign backing resource issued by Rust after its group budget is admitted. This adapter retains only platform Memory/store objects and performs raw byte, growth and atomic operations; Rust owns images, page choice, mappings and retirement. The backing never reaches a persistent or main-thread realm.",
  },
  {
    key: "host/src/program/memory-group-notification.ts::prepared::wasm-instance-authority::new WebAssembly.Instance(module, { env: { memory }, [G.MEMORY_GROUP_HOST_ACCESS_MODULE]: { publish: () => { if (!publication) return 1; try { publication.publish(); return 0; } catch (error) { publication.failed = true; publication.error = error; return 1; } } } })",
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
    key: "host/src/program/process-trap.ts::buildTrap::wasm-instance-authority::new WebAssembly.Instance(new WebAssembly.Module(bytes))",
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
    key: 'host/src/kernel/instance.ts::KernelInstance.#createKernelMemory::wasm-memory-authority::new WebAssembly.Memory({ initial: BigInt(initialPages), maximum: BigInt(maximumPages), shared: true, address: "i64", } as unknown as WebAssembly.MemoryDescriptor)',
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why:
      "This true-private memory64 branch creates the dedicated kernel linear memory at the kernel Wasm's declared minimum, with the host memory profile's ceiling.",
  },
  {
    key: "host/src/kernel/instance.ts::KernelInstance.#createKernelMemory::wasm-memory-authority::new WebAssembly.Memory({ // The linker's minimum; the ceiling remains the host budget. initial: initialPages, maximum: maximumPages, shared: true, })",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why:
      "This true-private memory32 branch creates the dedicated kernel linear memory at the kernel Wasm's declared minimum, with the host memory profile's ceiling.",
  },
  {
    key: "host/src/kernel/instance.ts::KernelInstance.init::wasm-instance-authority::WebAssembly.instantiate(module, importObject)",
    disposition: "kernel-control",
    authorityOwner: "kernel",
    why: "Instantiates the kernel module with its private kernel-memory import object.",
  },
  {
    key: "host/src/program/main.ts::centralizedThreadWorkerMain::wasm-instance-authority::new WebAssembly.Instance(module, (threadMainImports?.imports ?? guardedThreadImports) as WebAssembly.Imports)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This thread worker executes a user module against the activation-owned wrapped view of that process's imports.",
  },
  {
    key: "host/src/program/wasi.ts::wasiProgram::wasm-instance-authority::new WebAssembly.Instance(module, { env: { memory }, [WASI_HOST_MODULE]: { [WASI_HOST_CHANNEL]: new WebAssembly.Global({ value: \"i32\", mutable: false }, channelOffset), [WASI_HOST_SUBMIT]: submit, }, kernel, })",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The kernel's WASI module runs beside a WASI program, on that program's memory.",
  },
  {
    key: "host/src/program/main.ts::centralizedWorkerMain::wasm-instance-authority::WebAssembly.instantiate(module, mainImports.imports as unknown as WebAssembly.Imports)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "This replay-capable main activation receives reconstructed process imports and caller-owned process memory, never kernel memory.",
  },
  {
    key: "host/src/program/main.ts::centralizedWorkerMain::wasm-instance-authority::WebAssembly.instantiate(module, grouped ? grouped.imports(importObject, channelOffset, importFailures) : importObject)",
    disposition: "non-kernel",
    authorityOwner: "process-memory",
    why: "The SDK process path receives ordinary process imports or the admitted group's guarded imports, never kernel memory.",
  },
  {
    key: "host/src/kernel/scratch.ts::OwnedKernelScratchRegion.constructor::kernel-memory-store::this.#memory = memory",
    disposition: "scratch-core",
    why: "The unforgeable region constructor stores the factory-validated kernel memory in a true private slot so every lease can recheck current bounds.",
  },
  {
    key: "host/src/kernel/scratch.ts::allocateKernelScratchRegion::kernel-memory-escape::ownedKernelScratchRegionOwnerships.set(region, { memory, pointerWidth, instance: kernelInstance ?? null })",
    disposition: "scratch-core",
    why: "The allocator records the exact factory-proven memory, pointer width, and gated instance in a module-private WeakMap so test validation can authenticate the region without exposing its pointer.",
  },
  {
    key: "host/src/kernel/memory-groups.ts::MemoryGroups.#scratch::scratch-address-contract::scratch",
    disposition: "scratch-core", count: 1,
    why: "The region goes only to validateKernelScratchRegionOwnership, whose validated result enters the private slot. It makes no lease or pointer from the region it is given.",
  },
  {
    key: 'host/src/kernel/group-memory-transport.ts::GroupMemoryTransport.constructor::scratch-address-contract::scratch',
    disposition: 'scratch-core', count: 1,
    why: 'This exact constructor argument goes only to validateKernelScratchRegionOwnership before the validated projection enters the private bridge slot. The validator checks the allocator-owned WeakMap identity, actual Memory and matching gated kernel generation; it creates no lease or pointer from the structural input.',
  },
  {
    key: "host/src/kernel/scratch.ts::allocateKernelScratchRegion::scratch-allocator-call::allocator(capacity)",
    disposition: "scratch-core",
    why: "This is the sole allocator invocation; the returned pointer remains private and is validated with its requested capacity.",
  },
  {
    key: "host/src/kernel/host-adapter-manifest.ts::copyOf::kernel-view::new Uint8Array(memory.buffer, pointer, length)",
    disposition: "kernel-read",
    why: "The view over a module the kernel embeds (the syscall submit module or the fork resume generator) is created only after the kernel/Memory pair is authenticated, both scalars convert losslessly and the range is proven against the current buffer. It is copied immediately with the captured slice and never returned; the caller compiles only the private copy.",
  },
  {
    key: "host/src/kernel/driver.ts::KernelDriver.init::scratch-address-contract::runtimeAccess.instance()",
    disposition: "kernel-control",
    why: "The dedicated worker retrieves the gated façade through the package-private authority; raw callable exports never leave kernel/instance.ts.",
  },
  {
    key: "host/src/kernel/driver.ts::KernelDriver.pcmTransport::kernel-export-direct-use::ptrFn()",
    disposition: "kernel-control",
    why: "This exact no-argument export returns the start of the versioned PCM transport; `pcmTransport` immediately applies lossless pointer conversion plus a complete current-memory range check before publishing the descriptor.",
  },
  {
    key: "host/src/kernel/driver.ts::KernelDriver.#createTestAuthority::scratch-address-contract::options.instance",
    disposition: "kernel-control",
    why: "The module-secret test initializer assigns this instance only after both the allocator-private region ownership check and the entry-gate ownership check prove the same exact gated generation.",
  },
  {
    key: 'host/src/kernel/driver.ts::KernelDriver.init::scratch-region-factory-call::allocateKernelScratchRegion( this.#kernelMemory!, allocScratch, SCRATCH_SIZE, this.#kernelPointerWidth, "kernel syscall scratch", // WHY: the allocator call is scoped to this initialization entry, // but the resulting region survives it. Bind ownership to the // persistent gated generation, never the revocable scoped façade. this.#kernelInstance!, instance, )',
    disposition: "scratch-core",
    why: "The main channel region invokes allocation through the revocable init scope but binds the returned pointer and explicit channel capacity to the same generation's persistent private memory and gate owner.",
  },
  {
    key: 'host/src/kernel/driver.ts::KernelDriver.init::scratch-region-factory-call::allocateKernelScratchRegion( this.#kernelMemory!, allocScratch, 65536, this.#kernelPointerWidth, "kernel TCP scratch", this.#kernelInstance!, instance, )',
    disposition: "scratch-core",
    why: "The TCP region invokes allocation through the revocable init scope but binds its reviewed fixed capacity to the same generation's persistent private memory and gate owner before network callbacks can use it.",
  },
  {
    key: "host/src/kernel/instance.ts::KernelInstance.#buildImportObject::kernel-memory-return::memory",
    disposition: "kernel-control",
    why: "The dedicated memory is returned only as env.memory inside the private kernel import object consumed by the reviewed instantiation path or module-secret test companion.",
  },
  {
    key: 'host/src/kernel/instance.ts::KernelInstance.#requireApiScratch::scratch-region-factory-call::allocateKernelScratchRegion( this.#memory, allocator, KernelInstance.API_SCRATCH_SIZE, this.#kernelPtrWidth, "kernel public API scratch", this.#instance!, )',
    disposition: "scratch-core",
    why: "The public-wrapper scratch region binds the private Memory, exact gated instance, pointer width, and explicit 65,536-byte allocation before any temporary API transfer.",
  },
  {
    key: 'host/src/kernel/driver.ts::KernelDriver.#requireKgpuScratchRegion::scratch-region-factory-call::allocateKernelScratchRegion( this.#kernelMemory!, instance.exports.kernel_alloc_scratch as (size: number) => KernelPointer, KGPU_OUTBOX_CAPACITY, this.#kernelPointerWidth, "kernel kgpu scratch", this.#kernelInstance!, instance, )',
    disposition: "scratch-core",
    why: "The lazily created kgpu region allocates through the current entry's scope, binds the persistent gated generation, private Memory and the explicit outbox capacity, and is used only through synchronous checked leases for kernel_kgpu_drain and kernel_kgpu_complete.",
  },




  {
    key: "host/src/kernel/instance.ts::KernelInstance.constructor::kernel-memory-return::() => this.#memory",
    disposition: "kernel-control",
    why: "This closure is reachable only through the package-private worker WeakMap and returns the current private Memory to that dedicated worker, not to a public caller.",
  },
  {
    key: "host/src/kernel/instance.ts::KernelInstance.constructor::scratch-address-contract::testRuntime.instance ?? null",
    disposition: "kernel-control",
    why: "Only the module-secret test constructor can seed a deterministic instance; the resulting frozen test companion exposes no instance, Memory, export namespace, region, or arbitrary target dispatch.",
  },
  {
    key: "host/src/kernel/instance.ts::KernelInstance.init::kernel-memory-escape::WebAssembly.instantiate(module, importObject)",
    disposition: "kernel-control",
    why: "The engine receives the dedicated memory only through the private env.memory import object and returns one raw instance that is wrapped before publication.",
  },
  {
    key: "host/src/kernel/instance.ts::KernelInstance.init::scratch-address-contract::createKernelEntryGatedInstance( rawInstance, this.#kernelEntryGate, )",
    disposition: "kernel-control",
    why: "The raw engine instance is immediately converted to the frozen gate-bound façade before the private instance slot is assigned or any worker can observe it.",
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

  it("keeps the reviewed wake settlement scalar-only", () => {
    expect(kernelExportSignatureFromSnapshot(
      abiSnapshotSource,
      "kernel_settle",
    )).toBe("(i32) -> (i32)");
    expect(rustKernelExportParameters(
      kernelWasmApiSource,
      "kernel_settle",
    )).toEqual([{ name: "completing", type: "u32" }]);
  });

  it("rejects a same-Wasm-signature pointer-pair reorder", () => {
    const original =
      'pub extern "C" fn kernel_start(record_len: u32, record_ptr: *mut u8, capacity: u32) -> i32';
    const reordered =
      'pub extern "C" fn kernel_start(record_ptr: *mut u8, record_len: u32, capacity: u32) -> i32';
    expect(kernelWasmApiSource).toContain(original);
    const mutated = kernelWasmApiSource.replace(original, reordered);
    expect(() =>
      assertKernelScratchPointerRoleContract(mutated, "kernel_start"),
    ).toThrow(/kernel_start Rust\/host pointer-role drift/);
  });

  it("publishes only gated exports and package-private raw authority", () => {
    expect(hostKernelSource).not.toMatch(
      /\bgetMemory\s*\(\s*\)\s*:\s*WebAssembly\.Memory/,
    );
    expect(hostIndexSource).not.toContain("getKernelInstanceRuntimeAccess");
    expect(kernelEntryGateSource).toContain(
      'if (typeof value !== "function") continue;',
    );
    expect(kernelEntryGateSource).toContain("createKernelEntryScopedInstance(");
    expect(kernelScratchSource).toContain(
      "const binding = validatedKernelEntryCallable(instance, name);",
    );
    expect(kernelScratchSource).toMatch(
      /snapshot\[name\]\s*=\s*Object\.freeze\(\{\s*call:\s*binding\.call as KernelScratchExportFunction,\s*argumentCount:\s*binding\.argumentCount,\s*instance,\s*\}\);/,
    );
    expect(kernelScratchSource).toContain(
      ": invokeScopedKernelExport(scope, kernelExport.instance, name, converted);",
    );
    expect(hostKernelWorkerSource).not.toContain(
      "rejectReentrantKernelDispatch",
    );
    expect(hostKernelWorkerSource).toContain(
      "this.#runOrDeferChannelKernelEntry(",
    );
  });

  it("admits only reviewed kernel-memory views, writes, and allocator calls", () => {
    const result = auditWasmMemoryWrites({
      rootDir: repoRoot,
      sourceFiles: repositoryRuntimeSourceFiles(repoRoot),
      ownershipSeeds,
      allowances: auditAllowances,
      kernelExportNames: [...abiKernelExportNames],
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
        kernel_exports: [{ name: "kernel_pty_master_read" }],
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
      // kernel_ipc_shmdt has a live prefix relative
      // (kernel_ipc_shmdt_addr). The \b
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
      // value. Prefix-related live exports such as kernel_pty_master_read must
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
          `fn\\s+${helper}\\s*\\([^)]*ChannelScratchRegion`,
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

    // The kernel reads and parses the request itself, so the host must not
    // derive any of its limits again.
    for (const name of [
      "SPAWN_WIRE_MAX_BYTES",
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
