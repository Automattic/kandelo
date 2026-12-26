/**
 * The size of a process's memory and the place of its main syscall channel,
 * as the kernel decides them (`runtime_core::process_layout`). It keeps the
 * rest of the layout, which no host has a use for.
 */
import { PROCESS_LAYOUT_RECORD_BYTES } from "./generated/abi";
import { readRecordFields } from "./kernel-record";

export interface ProcessLayout {
  readonly ptrWidth: 4 | 8;
  readonly initialPages: number;
  readonly maximumPages: number;
  readonly channelOffset: number;
}

/** What a host allows a process. */
export interface ProcessMemoryLimits {
  readonly maximumPages: number;
  /** Threads of a program that does not say how many it may have. */
  readonly threads: number;
}

export function decodeProcessLayout(record: Uint8Array): ProcessLayout {
  const [ptrWidth, initialPages, maximumPages, channelOffset] =
    readRecordFields(record, PROCESS_LAYOUT_RECORD_BYTES / 8);
  return { ptrWidth: ptrWidth === 8 ? 8 : 4, initialPages, maximumPages, channelOffset };
}
