/**
 * How whoever owns a computer asks it to run a program: one request, which the
 * kernel reads (`runtime_core::owner_program`). Nothing here decides anything.
 */
import { ERRNO, COMPUTER_REQUEST_WIRE } from "../generated/abi";
import { ComputerRequestError } from "./request-record";
import { encodeMemoryGroupCreate, encodeMemoryGroupName, type MemoryGroupLaunch } from "./memory-group-launch";
import { processMetadataBytes, type ProcessMetadataEntry } from "./process-metadata-entry";

const WIRE = COMPUTER_REQUEST_WIRE.runProgram;

export interface OwnerProgram {
  readonly argv: readonly ProcessMetadataEntry[];
  readonly env: readonly ProcessMetadataEntry[];
  readonly cwd?: string;
  readonly uid?: number;
  readonly gid?: number;
  readonly groups?: readonly number[];
  /** Most pages of memory. Without it the program gets what the computer gives. */
  readonly maxPages?: number;
  /** Descriptors 0 to 2 are a terminal of this size, or of the usual one. */
  readonly terminal?: { readonly rows?: number; readonly columns?: number };
  readonly memoryGroup?: MemoryGroupLaunch;
}

/** The body of the request. */
export function encodeOwnerProgram(program: OwnerProgram): Uint8Array<ArrayBuffer> {
  const { argv, env, terminal, memoryGroup } = program;
  const uid = id(program.uid ?? 0), gid = id(program.gid ?? 0);
  const groups = new Uint8Array((program.groups?.length ?? 0) * 4);
  program.groups?.forEach((group, index) => new DataView(groups.buffer).setUint32(index * 4, id(group), true));
  const texts: Uint8Array[] = [groupBytes(memoryGroup), groups, new TextEncoder().encode(program.cwd ?? ""),
    ...argv.map(processMetadataBytes), ...env.map(processMetadataBytes)];
  const { fields } = WIRE;
  const body = new Uint8Array(texts.reduce<number>((sum, text) => sum + 4 + text.byteLength, fields.texts));
  const view = new DataView(body.buffer);
  const word = (at: number, value: number): void => view.setUint32(at, value, true);
  word(fields.user, uid);
  word(fields.group, gid);
  word(fields.maximumPages, program.maxPages ?? 0);
  word(fields.streams, terminal ? WIRE.streams.terminal : WIRE.streams.pipes);
  if (terminal?.rows != null && terminal.columns != null) {
    view.setUint16(fields.rows, terminal.rows, true);
    view.setUint16(fields.columns, terminal.columns, true);
  }
  const { none, join, create } = WIRE.memoryGroups;
  word(fields.memoryGroup, memoryGroup === undefined ? none : "create" in memoryGroup ? create : join);
  word(fields.arguments, argv.length);
  word(fields.variables, env.length);
  let at: number = fields.texts;
  for (const text of texts) {
    word(at, text.byteLength);
    body.set(text, at + 4);
    at += 4 + text.byteLength;
  }
  return body;
}

/** A user or group ID that the request can carry. WHY: `setUint32` makes 0, and
 * so root, of what is no number. The kernel decides which numbers are good. */
function id(value: number): number {
  if (value >>> 0 !== value) throw new ComputerRequestError(`${value} is no user or group ID`, ERRNO.EINVAL);
  return value;
}

function groupBytes(launch: MemoryGroupLaunch | undefined): Uint8Array {
  if (launch === undefined) return new Uint8Array(0);
  const bytes = "create" in launch
    ? encodeMemoryGroupCreate(launch.create, launch.joinExisting) : encodeMemoryGroupName(launch.name);
  if (bytes === null) throw new ComputerRequestError("the memory group cannot be one", ERRNO.EINVAL);
  return bytes;
}

/** `given`, and each of `usual` whose name it does not have. */
export function withVariables(given: readonly string[], usual: readonly string[]): string[] {
  const named = new Set(given.map((entry) => entry.split("=", 1)[0]));
  return [...given, ...usual.filter((entry) => !named.has(entry.split("=", 1)[0]))];
}
