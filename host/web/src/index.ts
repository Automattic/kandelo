export type { MemoryGroupUsage, MemoryGroupAdmissionUsage, MemoryGroupBackingUsage } from '../../src/memory-group-usage';
// Browser-compatible exports (zero Node.js dependencies)
export { WasmPosixKernel } from "../../src/kernel";
export type { KernelCallbacks } from "../../src/kernel";
export { CentralizedKernelWorker } from "../../src/kernel-worker";
export type {
  CentralizedKernelCallbacks,
  ThreadChannelAttachment,
} from "../../src/kernel-worker";
export type { DirectSyscallCount, ProcessSnapshot, SyscallTraceEvent } from "../../src/process-answers";
export { SYSCALL_NAMES } from "../../src/kernel-worker";
export { BrowserWorkerAdapter } from "./worker-adapter-browser";
export { patchWasmForThread } from "../../src/worker-main";
export type {
  HostFileOffset,
  KernelConfig,
  PathconfValue,
  PlatformIO,
  StatResult,
  StatfsResult,
} from "../../src/types";
export type { WorkerAdapter, WorkerHandle } from "../../src/worker-adapter";
export type { HostDiagnostic } from "../../src/host-diagnostic";
export type { BrowserCorsProxyConfig } from "../../src/networking/web-gateway";

export type { VfsChangeEvent, VfsChangeKind, VfsChangeListener } from "../../src/vfs/types";

export type { ProcessGenerationEvent } from "../../src/process-generation-observation";

export type { LinuxOptions, LinuxDistro } from "../../src/linux/engine";

export { BrowserKernel } from "./browser-kernel-host";
export type {
  BrowserKernelBootOptions,
  BrowserKernelOpfsImageInitOptions,
  BrowserKernelOptions,
  BrowserKernelOwnedImageBootOptions,
  BrowserKernelOwnedImageInitOptions,
  BrowserKernelSavedDiskInitOptions,
} from "./browser-kernel-host";
