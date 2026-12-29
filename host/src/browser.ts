export type { MemoryGroupUsage, MemoryGroupAdmissionUsage, MemoryGroupBackingUsage } from './memory-group-usage';
// Browser-compatible exports (zero Node.js dependencies)
export { SYSCALL_NAMES } from "./kernel-worker";
export type { DirectSyscallCount, ProcessSnapshot, SyscallTraceEvent } from "./process-answers";
export type { HostDiagnostic } from "./host-diagnostic";
export type { BrowserCorsProxyConfig } from "./networking/web-gateway";

export type { VfsChangeEvent, VfsChangeKind, VfsChangeListener } from "./vfs/types";

export type { ProcessGenerationEvent } from "./process-generation-observation";

export type { LinuxOptions, LinuxDistro } from "./linux/engine";
