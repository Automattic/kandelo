import {
  ABI_VERSION,
  CH_DATA,
  CH_DATA_SIZE,
  CH_HEADER_SIZE,
  CH_TOTAL_SIZE,
  HOST_ADAPTER_MANIFEST_FIELDS,
  HOST_ADAPTER_MANIFEST_MAGIC,
  HOST_ADAPTER_MANIFEST_SIZE,
  HOST_ADAPTER_MANIFEST_VERSION,
  HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS,
  HOST_ADAPTER_VERSION,
  HOST_ADAPTER_WORKER_FEATURES,
} from "./generated/abi";
import {
  hasValidatedKernelEntryExport,
  validateKernelEntryMemoryOwnership,
} from "./kernel-entry-gate";

export interface HostAdapterManifest {
  magic: number;
  manifestVersion: number;
  manifestSize: number;
  abiVersion: number;
  requiredHostAdapterVersion: number;
  requiredWorkerFeatures: number;
  optionalKernelFeatures: number;
  channelHeaderSize: number;
  channelDataOffset: number;
  channelDataSize: number;
  channelMinSize: number;
}

export function detectHostAdapterWorkerFeatures(): number {
  let features = 0;
  if (typeof SharedArrayBuffer === "function") {
    features |= HOST_ADAPTER_WORKER_FEATURES.shared_array_buffer;
  }
  if (typeof Atomics.wait === "function") {
    features |= HOST_ADAPTER_WORKER_FEATURES.atomics_wait;
  }
  const atomicsWithWaitAsync = Atomics as typeof Atomics & {
    waitAsync?: unknown;
  };
  if (typeof atomicsWithWaitAsync.waitAsync === "function") {
    features |= HOST_ADAPTER_WORKER_FEATURES.atomics_wait_async;
  }
  return features;
}

export function readKernelHostAdapterManifest(
  instance: WebAssembly.Instance,
  memory: WebAssembly.Memory,
): HostAdapterManifest {
  // WHY: a valid pointer in one kernel generation says nothing about a
  // different generation's Memory. Authenticate the pair before reading any
  // bytes so a larger unrelated linear memory cannot satisfy the range check.
  validateKernelEntryMemoryOwnership(instance, memory);
  const pointer = wasmPointerToNumber(
    requiredManifestExportValue(
      instance,
      "kernel_host_adapter_manifest_ptr",
    ),
    "kernel_host_adapter_manifest_ptr",
  );
  const length = wasmPointerToNumber(
    requiredManifestExportValue(
      instance,
      "kernel_host_adapter_manifest_len",
    ),
    "kernel_host_adapter_manifest_len",
  );
  if (length < HOST_ADAPTER_MANIFEST_SIZE) {
    throw new Error(
      `kernel host adapter manifest is too small: ${length} bytes ` +
        `(expected at least ${HOST_ADAPTER_MANIFEST_SIZE})`,
    );
  }
  const buffer = memory.buffer;
  const memoryByteLength = buffer.byteLength;
  if (pointer > memoryByteLength - HOST_ADAPTER_MANIFEST_SIZE) {
    throw new Error(
      `kernel host adapter manifest is out of bounds: ptr=${pointer} ` +
        `size=${HOST_ADAPTER_MANIFEST_SIZE} memory=${memoryByteLength}`,
    );
  }

  const view = new DataView(
    buffer,
    pointer,
    HOST_ADAPTER_MANIFEST_SIZE,
  );
  return {
    magic: u32(view, "magic"),
    manifestVersion: u16(view, "manifestVersion"),
    manifestSize: u16(view, "manifestSize"),
    abiVersion: u32(view, "abiVersion"),
    requiredHostAdapterVersion: u32(view, "requiredHostAdapterVersion"),
    requiredWorkerFeatures: u32(view, "requiredWorkerFeatures"),
    optionalKernelFeatures: u32(view, "optionalKernelFeatures"),
    channelHeaderSize: u32(view, "channelHeaderSize"),
    channelDataOffset: u32(view, "channelDataOffset"),
    channelDataSize: u32(view, "channelDataSize"),
    channelMinSize: u32(view, "channelMinSize"),
  };
}

/** The Wasm modules the kernel carries for its hosts. */
const KERNEL_EMBEDDED_MODULES = {
  /** crates/syscall-submit for memory32 programs. */
  syscallSubmit32: {
    pointer: "kernel_syscall_submit_module32_ptr",
    length: "kernel_syscall_submit_module32_len",
    label: "syscall submit module",
  },
  /** crates/syscall-submit for memory64 programs. */
  syscallSubmit64: {
    pointer: "kernel_syscall_submit_module64_ptr",
    length: "kernel_syscall_submit_module64_len",
    label: "memory64 syscall submit module",
  },
  /** crates/wasi: the functions that WASI programs import. */
  wasi: {
    pointer: "kernel_wasi_module32_ptr",
    length: "kernel_wasi_module32_len",
    label: "WASI module",
  },
  /** crates/fork-resume: the resume generator for on-demand fork programs. */
  forkResume: {
    pointer: "kernel_fork_resume_module32_ptr",
    length: "kernel_fork_resume_module32_len",
    label: "fork resume module",
  },
  /** [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
   * crates/retirement-checks: adds checks to programs on JavaScriptCore. */
  retirementChecks: {
    pointer: "kernel_retirement_checks_module32_ptr",
    length: "kernel_retirement_checks_module32_len",
    label: "retirement checks module",
  },
  /** crates/kandelo-net: answers a guest's internet connections with web requests. */
  netGateway: {
    pointer: "kernel_net_gateway_module32_ptr",
    length: "kernel_net_gateway_module32_len",
    label: "network gateway module",
  },
  /** crates/wasm-artifact: reads and judges Wasm files. */
  wasmReader: {
    pointer: "kernel_wasm_reader_module32_ptr",
    length: "kernel_wasm_reader_module32_len",
    label: "Wasm reader module",
  },
} as const;

/**
 * Copy a Wasm module the kernel embeds out of kernel memory: a syscall
 * submit module, for memory32 or memory64 programs, the WASI module, the fork
 * resume generator, the retirement checks rewriter, the network gateway or the
 * reader of Wasm files.
 *
 * WHY here: this is the same read as the manifest above (two scalar exports
 * naming a range of kernel data), so it shares the ownership check, the
 * scalar-only export access and the range proof. The caller compiles the
 * returned private copy; no view over kernel memory leaves this function.
 */
export function readKernelEmbeddedModuleBytes(
  instance: WebAssembly.Instance,
  memory: WebAssembly.Memory,
  which: keyof typeof KERNEL_EMBEDDED_MODULES,
): Uint8Array<ArrayBuffer> {
  const exports = KERNEL_EMBEDDED_MODULES[which];
  validateKernelEntryMemoryOwnership(instance, memory);
  const pointer = wasmPointerToNumber(
    requiredManifestExportValue(instance, exports.pointer),
    exports.pointer,
  );
  const length = wasmPointerToNumber(
    requiredManifestExportValue(instance, exports.length),
    exports.length,
  );
  const buffer = memory.buffer;
  const memoryByteLength = buffer.byteLength;
  if (length === 0 || length > memoryByteLength || pointer > memoryByteLength - length) {
    throw new Error(
      `kernel ${exports.label} is out of bounds: ptr=${pointer} ` +
        `len=${length} memory=${memoryByteLength}`,
    );
  }
  const view = new Uint8Array(buffer, pointer, length);
  // slice() copies into a fresh, unshared ArrayBuffer.
  return view.slice() as Uint8Array<ArrayBuffer>;
}

export function validateKernelHostAdapterManifest(
  instance: WebAssembly.Instance,
  memory: WebAssembly.Memory,
  supportedFeatures = detectHostAdapterWorkerFeatures(),
): HostAdapterManifest {
  const manifest = readKernelHostAdapterManifest(instance, memory);

  if (manifest.magic !== HOST_ADAPTER_MANIFEST_MAGIC) {
    throw new Error(
      `kernel host adapter manifest has invalid magic: ${manifest.magic}`,
    );
  }
  if (manifest.manifestVersion !== HOST_ADAPTER_MANIFEST_VERSION) {
    throw new Error(
      `kernel host adapter manifest version ${manifest.manifestVersion} ` +
        `is not supported by host manifest reader ${HOST_ADAPTER_MANIFEST_VERSION}`,
    );
  }
  if (manifest.manifestSize !== HOST_ADAPTER_MANIFEST_SIZE) {
    throw new Error(
      `kernel host adapter manifest size ${manifest.manifestSize} ` +
        `does not match host reader size ${HOST_ADAPTER_MANIFEST_SIZE}`,
    );
  }
  if (manifest.abiVersion !== ABI_VERSION) {
    throw new Error(
      `kernel host adapter manifest ABI version ${manifest.abiVersion} ` +
        `does not match host ABI version ${ABI_VERSION}`,
    );
  }
  // The kernel-host version is exact: the kernel and host ship together, and
  // a kernel-host-only change bumps it without bumping ABI_VERSION.
  if (manifest.requiredHostAdapterVersion !== HOST_ADAPTER_VERSION) {
    throw new Error(
      `kernel was built for kernel-host version ` +
        `${manifest.requiredHostAdapterVersion}, but this host is ` +
        `${HOST_ADAPTER_VERSION}; rebuild the kernel and host together`,
    );
  }

  const missingFeatures =
    manifest.requiredWorkerFeatures & ~supportedFeatures;
  if (missingFeatures !== 0) {
    throw new Error(
      `kernel requires unsupported worker features: ` +
        formatFeatureMask(missingFeatures),
    );
  }

  assertManifestChannelField(
    "channel header size",
    manifest.channelHeaderSize,
    CH_HEADER_SIZE,
  );
  assertManifestChannelField(
    "channel data offset",
    manifest.channelDataOffset,
    CH_DATA,
  );
  assertManifestChannelField(
    "channel data size",
    manifest.channelDataSize,
    CH_DATA_SIZE,
  );
  assertManifestChannelField(
    "channel minimum size",
    manifest.channelMinSize,
    CH_TOTAL_SIZE,
  );

  for (
    let index = 0;
    index < HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS.length;
    index++
  ) {
    const exportName = HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS[index]!;
    if (!hasValidatedKernelEntryExport(instance, exportName)) {
      throw new Error(
        `kernel wasm is missing required host adapter export ${exportName}`,
      );
    }
  }

  return manifest;
}

/** One of the numbers that say where something is in the kernel file. */
function requiredManifestExportValue(
  instance: WebAssembly.Instance, name: `kernel_${string}_${"ptr" | "len"}`,
): number | bigint {
  const value = instance.exports[name];
  if (typeof value !== "function") throw new Error(`kernel wasm is missing required host adapter export ${name}`);
  const result: unknown = value();
  if (typeof result !== "number" && typeof result !== "bigint") {
    throw new Error(`kernel export ${name} did not return a Wasm scalar`);
  }
  return result;
}

function wasmPointerToNumber(value: number | bigint, exportName: string): number {
  const numberValue = typeof value === "bigint"
    ? Number(value)
    : value;
  if (
    !Number.isSafeInteger(numberValue) ||
    numberValue < 0
  ) {
    throw new Error(
      `${exportName} returned invalid manifest pointer/length ${String(value)}`,
    );
  }
  return numberValue;
}

function u16(
  view: DataView,
  field: keyof typeof HOST_ADAPTER_MANIFEST_FIELDS,
): number {
  return view.getUint16(HOST_ADAPTER_MANIFEST_FIELDS[field].offset, true) as number;
}

function u32(
  view: DataView,
  field: keyof typeof HOST_ADAPTER_MANIFEST_FIELDS,
): number {
  return view.getUint32(HOST_ADAPTER_MANIFEST_FIELDS[field].offset, true) as number;
}

function assertManifestChannelField(
  label: string,
  actual: number,
  expected: number,
): void {
  if (actual !== expected) {
    throw new Error(
      `kernel host adapter manifest ${label} ${actual} ` +
        `does not match generated host ABI value ${expected}`,
    );
  }
}

function formatFeatureMask(mask: number): string {
  const names: string[] = [];
  let knownMask = 0;
  const entries = Object.entries(HOST_ADAPTER_WORKER_FEATURES);
  for (let index = 0; index < entries.length; index++) {
    const entry = entries[index]!;
    const name = entry[0];
    const bit = entry[1];
    knownMask |= bit;
    if ((mask & bit) !== 0) {
      names.push(name);
    }
  }
  const unknown = mask & ~knownMask;
  if (unknown !== 0) {
    names.push(`unknown(0x${unknown.toString(16)})`);
  }
  return names.length === 0
    ? "none"
    : names.join(", ") as string;
}
