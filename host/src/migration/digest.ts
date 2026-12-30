/**
 * Digest of the program memories of a frozen machine.
 *
 * A copy that followed the replication log of a machine to its seal must
 * hold the state of that machine (docs/architecture.md, "Take-over"). Each
 * host takes a `MachineCheckpoint` of its frozen machine and digests it
 * here, and the embedder compares the two lists before the copy runs on as
 * the machine. A region that differs names the process that left the log.
 *
 * The kernel memory is not a region. It holds what belongs to one host:
 * the handles of that host, the shift of its clock, its Workers, and the
 * replication log itself, which one machine records and the other replays.
 *
 * WHY TypeScript: the host alone holds the memories of the processes, and
 * `crypto.subtle` is the digest that the Node.js and browser hosts share.
 */
import type { MachineCheckpoint } from "./checkpoint";

/** One memory of a machine: `process:<pid>` or `group:<resource>`. */
export interface RegionDigest {
  region: string;
  bytes: number;
  sha256: string;
}

async function sha256(bytes: Uint8Array): Promise<string> {
  // `crypto.subtle` refuses a view of a SharedArrayBuffer.
  const own = bytes.buffer instanceof ArrayBuffer ? bytes as Uint8Array<ArrayBuffer> : new Uint8Array(bytes);
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", own));
  return Array.from(digest, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

/** The digest of each program memory of `checkpoint`, in the order of the
 * pids, then of the memory groups. */
export async function machineDigest(checkpoint: MachineCheckpoint): Promise<RegionDigest[]> {
  const memories: [region: string, memory: Uint8Array][] = [
    ...checkpoint.processes
      .filter((process) => process.memory !== undefined)
      .sort((left, right) => left.pid - right.pid)
      .map((process): [string, Uint8Array] => [`process:${process.pid}`, process.memory!]),
    ...[...checkpoint.groupMemories]
      .sort((left, right) => (left.resource < right.resource ? -1 : 1))
      .map((group): [string, Uint8Array] => [`group:${group.resource}`, group.memory]),
  ];
  return Promise.all(memories.map(async ([region, memory]) => (
    { region, bytes: memory.byteLength, sha256: await sha256(memory) }
  )));
}

/** The regions that the two machines do not hold alike, a region that only
 * one of them has included. Empty when the machines agree. */
export function differingRegions(left: RegionDigest[], right: RegionDigest[]): string[] {
  const of = (digests: RegionDigest[]) => new Map(digests.map((digest) => [digest.region, digest.sha256]));
  const [mine, theirs] = [of(left), of(right)];
  return [...new Set([...mine.keys(), ...theirs.keys()])].filter((region) => mine.get(region) !== theirs.get(region));
}
