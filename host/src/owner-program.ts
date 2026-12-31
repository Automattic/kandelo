/**
 * How whoever owns a machine asks it to run a program: one request, which the
 * kernel reads (`runtime_core::owner_program`). Nothing here decides anything.
 */
import { PreparedExecTargetError } from "./exec-target";
import { ERRNO, MACHINE_REQUEST_WIRE } from "./generated/abi";
import { AnswerReader, joinPieces } from "./machine-request";
import { encodeMemoryGroupCreate, encodeMemoryGroupName, type MemoryGroupLaunch } from "./memory-group-launch";
import { processMetadataBytes, type ProcessMetadataEntry } from "./process-metadata-entry";

const WIRE = MACHINE_REQUEST_WIRE.runProgram;

export interface OwnerProgram {
  readonly argv: readonly ProcessMetadataEntry[];
  readonly env: readonly ProcessMetadataEntry[];
  readonly cwd?: string;
  readonly uid?: number;
  readonly gid?: number;
  /** Most pages of memory. Without it the program gets what the machine gives. */
  readonly maxPages?: number;
  readonly maxAddr?: number;
  /** Descriptors 0 to 2 are a terminal of this size, or of the usual one. */
  readonly terminal?: { readonly rows?: number; readonly columns?: number };
  readonly memoryGroup?: MemoryGroupLaunch;
}

/** The body of the request. */
export function encodeOwnerProgram(program: OwnerProgram): Uint8Array<ArrayBuffer> {
  const { argv, env, terminal, memoryGroup } = program;
  const texts: Uint8Array[] = [groupBytes(memoryGroup), new TextEncoder().encode(program.cwd ?? ""),
    ...argv.map(processMetadataBytes), ...env.map(processMetadataBytes)];
  const { fields } = WIRE;
  const body = new Uint8Array(texts.reduce<number>((sum, text) => sum + 4 + text.byteLength, fields.texts));
  const view = new DataView(body.buffer);
  const word = (at: number, value: number): void => view.setUint32(at, value, true);
  word(fields.user, program.uid ?? 0);
  word(fields.group, program.gid ?? 0);
  word(fields.maximumPages, program.maxPages ?? 0);
  view.setBigUint64(fields.mappingsEnd, BigInt(program.maxAddr ?? 0), true);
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

function groupBytes(launch: MemoryGroupLaunch | undefined): Uint8Array {
  if (launch === undefined) return new Uint8Array(0);
  const bytes = "create" in launch
    ? encodeMemoryGroupCreate(launch.create, launch.joinExisting) : encodeMemoryGroupName(launch.name);
  if (bytes === null) throw new PreparedExecTargetError("The memory group cannot be one", ERRNO.EINVAL);
  return bytes;
}

/**
 * Listen to the answer. `made` hears the number of the process, before anything
 * of the program runs. `over` hears that it is about to, or why it cannot.
 */
export function ownerProgramAnswer(
  made: (pid: number) => void, over: (pid: number | undefined, refusal?: PreparedExecTargetError) => void,
): (pieces: Uint8Array[], end?: number) => void {
  const all: Uint8Array[] = [];
  let pid: number | undefined;
  return (pieces, end) => {
    all.push(...pieces);
    if (pid === undefined && all.length > 0) made(pid = new AnswerReader(joinPieces(all)).word());
    if (end === undefined) return;
    if (end === 0) return over(pid);
    const reason = pid === undefined ? "" : new TextDecoder().decode(joinPieces(all, 4));
    over(pid, reason === ""
      ? new PreparedExecTargetError("the kernel could not start the program", end, false)
      : new PreparedExecTargetError(`the program is not runnable: ${reason}`, end));
  };
}
