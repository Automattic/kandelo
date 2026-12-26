export type { MemoryGroupUsage, MemoryGroupAdmissionUsage, MemoryGroupBackingUsage } from './memory-group-usage';
// Browser-compatible exports (zero Node.js dependencies)
export { WasmPosixKernel } from "./kernel";
export type { KernelCallbacks } from "./kernel";
export { CentralizedKernelWorker } from "./kernel-worker";
export type {
  CentralizedKernelCallbacks,
  ProcessSnapshot,
  SyscallTraceEvent,
  ThreadChannelAttachment,
} from "./kernel-worker";
export { SYSCALL_NAMES } from "./kernel-worker";
export { BrowserWorkerAdapter } from "./worker-adapter-browser";
export { patchWasmForThread } from "./worker-main";
export type {
  HostFileOffset,
  KernelConfig,
  PathconfValue,
  PlatformIO,
  StatResult,
  StatfsResult,
} from "./types";
export type { WorkerAdapter, WorkerHandle } from "./worker-adapter";
export type { HostDiagnostic } from "./host-diagnostic";
export { BrowserCorsProxy, validateBrowserCorsProxyConfig } from "./networking/browser-cors-proxy";
export type {
  BrowserCorsProxyConfig,
  HttpHeaderOccurrence,
} from "./networking/browser-cors-proxy";

export type { VfsChangeEvent, VfsChangeKind, VfsChangeListener } from "./vfs/types";

export type { ProcessGenerationEvent } from "./process-generation-observation";

export type { LinuxOptions, LinuxDistro } from "./linux/engine";
