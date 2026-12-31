/** What a host reads out of the kernel's file: whether the two fit, and the Wasm
 * modules that the kernel carries for its hosts. */
import {
  ABI_VERSION,
  HOST_ADAPTER_MANIFEST_FIELDS,
  HOST_ADAPTER_MANIFEST_MAGIC,
  HOST_ADAPTER_MANIFEST_SIZE,
  HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS,
  HOST_ADAPTER_VERSION,
  HOST_ADAPTER_WORKER_FEATURES,
} from "./generated/abi";
import { hasValidatedKernelEntryExport, validateKernelEntryMemoryOwnership } from "./kernel-entry-gate";

/** What this engine can do, as bits of `HOST_ADAPTER_WORKER_FEATURES`. */
export function detectHostAdapterWorkerFeatures(): number {
  const has = {
    shared_array_buffer: typeof SharedArrayBuffer === "function",
    atomics_wait: typeof Atomics.wait === "function",
    atomics_wait_async: typeof (Atomics as { waitAsync?: unknown }).waitAsync === "function",
  };
  return Object.entries(HOST_ADAPTER_WORKER_FEATURES)
    .reduce((features, [name, bit]) => has[name as keyof typeof has] ? features | bit : features, 0);
}

/** One of the numbers that say where something is in the kernel's memory. */
function place(instance: WebAssembly.Instance, name: `kernel_${string}_${"ptr" | "len"}`): number {
  const value = instance.exports[name];
  if (typeof value !== "function") throw new Error(`kernel wasm is missing required host adapter export ${name}`);
  const result = Number(value());
  if (!Number.isSafeInteger(result) || result < 0) throw new Error(`${name} returned ${result}`);
  return result;
}

/** A copy of what the kernel has at `<name>_ptr`. */
function copyOf(instance: WebAssembly.Instance, memory: WebAssembly.Memory, name: `kernel_${string}`): Uint8Array<ArrayBuffer> {
  // Another kernel's pointer says nothing about this memory.
  validateKernelEntryMemoryOwnership(instance, memory);
  const pointer = place(instance, `${name}_ptr`);
  const length = place(instance, `${name}_len`);
  const { byteLength } = memory.buffer;
  if (length === 0 || length > byteLength || pointer > byteLength - length) {
    throw new Error(`${name} is out of bounds: ptr=${pointer} len=${length} memory=${byteLength}`);
  }
  return new Uint8Array(new Uint8Array(memory.buffer, pointer, length));
}

const EMBEDDED_MODULES = {
  /** crates/syscall-submit for memory32 programs. */
  syscallSubmit32: "kernel_syscall_submit_module32",
  /** crates/syscall-submit for memory64 programs. */
  syscallSubmit64: "kernel_syscall_submit_module64",
  /** crates/wasi: the functions that WASI programs import. */
  wasi: "kernel_wasi_module32",
  /** crates/fork-resume: the resume generator for on-demand fork programs. */
  forkResume: "kernel_fork_resume_module32",
  /** [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP]
   * crates/retirement-checks: adds checks to programs on JavaScriptCore. */
  retirementChecks: "kernel_retirement_checks_module32",
  /** crates/kandelo-net: answers a guest's internet connections with web requests. */
  netGateway: "kernel_net_gateway_module32",
  /** crates/wasm-artifact: reads and judges Wasm files. */
  wasmReader: "kernel_wasm_reader_module32",
} as const;

/** The file of a Wasm module that the kernel carries. */
export function readKernelEmbeddedModuleBytes(
  instance: WebAssembly.Instance, memory: WebAssembly.Memory, which: keyof typeof EMBEDDED_MODULES,
): Uint8Array<ArrayBuffer> {
  return copyOf(instance, memory, EMBEDDED_MODULES[which]);
}

/**
 * Refuse a kernel that this host cannot run. Its version for hosts must be the
 * same one, because both are built together. That covers the sizes and places
 * of everything that they share.
 */
export function validateKernelHostAdapterManifest(
  instance: WebAssembly.Instance, memory: WebAssembly.Memory, supportedFeatures = detectHostAdapterWorkerFeatures(),
): void {
  const manifest = copyOf(instance, memory, "kernel_host_adapter_manifest");
  if (manifest.byteLength !== HOST_ADAPTER_MANIFEST_SIZE) {
    throw new Error(`kernel host adapter manifest has ${manifest.byteLength} bytes, not ${HOST_ADAPTER_MANIFEST_SIZE}`);
  }
  const view = new DataView(manifest.buffer);
  const field = (name: "magic" | "abiVersion" | "requiredHostAdapterVersion" | "requiredWorkerFeatures") =>
    view.getUint32(HOST_ADAPTER_MANIFEST_FIELDS[name].offset, true);

  if (field("magic") !== HOST_ADAPTER_MANIFEST_MAGIC) {
    throw new Error(`kernel host adapter manifest has invalid magic: ${field("magic")}`);
  }
  if (field("abiVersion") !== ABI_VERSION) {
    throw new Error(`the kernel has program ABI ${field("abiVersion")}, but this host has ${ABI_VERSION}`);
  }
  if (field("requiredHostAdapterVersion") !== HOST_ADAPTER_VERSION) {
    throw new Error(`kernel was built for kernel-host version ${field("requiredHostAdapterVersion")}, `
      + `but this host is ${HOST_ADAPTER_VERSION}; rebuild the kernel and host together`);
  }
  const missing = field("requiredWorkerFeatures") & ~supportedFeatures;
  if (missing !== 0) {
    const names = Object.entries(HOST_ADAPTER_WORKER_FEATURES).filter(([, bit]) => missing & bit).map(([name]) => name);
    throw new Error(`kernel requires unsupported worker features: ${names.join(", ")} (0x${missing.toString(16)})`);
  }
  for (const name of HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS) {
    if (!hasValidatedKernelEntryExport(instance, name)) {
      throw new Error(`kernel wasm is missing required host adapter export ${name}`);
    }
  }
}
