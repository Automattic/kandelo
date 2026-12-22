// Both hosts execute and fingerprint the same guest workloads.
export const SYSCALL_IO_PROGRAMS = [
  "pipe-throughput",
  "file-throughput",
  "syscall-latency",
  "blocking-wait",
  "ipc-latency",
] as const;
