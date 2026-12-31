/**
 * What the host knows of a computer before its first program, as the one record
 * that the kernel reads (`kandelo_shared::computer_start_wire`). The kernel
 * checks it and says why a computer does not start.
 */
import { PcmTransportMode } from "../audio/pcm-transport";
import { DEFAULT_KERNEL_MAX_PAGES } from "../shared/constants";
import { COMPUTER_START_WIRE as WIRE } from "../generated/abi";
import type { KernelConfig, NetworkIO } from "../shared/types";
import { sha256Words, type ImageIntegrity } from "../vfs/image-integrity";
import type { SavedComputerOptions } from "../vfs/saved-computer";

const { fields: FIELD, flags: FLAG } = WIRE;

export interface ComputerStart {
  readonly config: KernelConfig;
  readonly contract: Uint8Array | null;
  /** What the GPU worker can do (`KgpuHost.abilities`), if there is one. */
  readonly gpu?: { readonly runs: boolean; readonly renders: boolean };
  readonly image?: { readonly length: number; readonly integrity: ImageIntegrity | null };
  readonly nosuid: boolean;
  /** The disk, if this is a saved computer. An image is what a new one is made of. */
  readonly savedComputer?: Pick<SavedComputerOptions, "disk" | "mustExist">;
  readonly network?: NetworkIO;
}

export function encodeComputerStart(start: ComputerStart): Uint8Array<ArrayBuffer> {
  const { config, contract, gpu, image, savedComputer, network } = start;
  const newDisk = savedComputer?.disk?.installImageSha256;
  const digest = newDisk ?? image?.integrity?.imageSha256;
  const { exchange, imageBuildDeterminism: build, memoryGroups } = config;
  const record = new Uint8Array(WIRE.bytes);
  const view = new DataView(record.buffer);
  const set = (field: number, ...values: (number | bigint)[]) => {
    values.forEach((value, index) => view.setBigUint64(8 * (field + index), BigInt(value), true));
  };
  const flags: [boolean, number][] = [
    [digest !== undefined, FLAG.hasImageDigest],
    [start.nosuid, FLAG.nosuid],
    [savedComputer !== undefined, FLAG.savedComputer],
    [newDisk !== undefined, FLAG.newDisk],
    [savedComputer?.disk !== undefined && newDisk === undefined, FLAG.diskOnly],
    [savedComputer?.mustExist === true, FLAG.diskMustExist],
    [build !== undefined, FLAG.imageBuild],
    [exchange?.activation !== "off", FLAG.exchangeOnDemand],
    [memoryGroups?.provisionAtConstruction === true, FLAG.provisionAtConstruction],
    [gpu !== undefined, FLAG.display],
    [gpu?.runs === true, FLAG.gpuRuns],
    [gpu?.renders === true, FLAG.gpuRenders],
    [contract !== null, FLAG.hasContract],
    [config.enableSyscallLog === true || config.syscallLogPtrWidth === 4, FLAG.logCalls32],
    [config.enableSyscallLog === true || config.syscallLogPtrWidth === 8, FLAG.logCalls64],
    [network !== undefined && network.leadsOut !== false, FLAG.wayOut],
    [network?.takesUdp === true, FLAG.wayOutTakesUdp],
    [config.devicesOpen === true, FLAG.devicesOpen],
  ];
  set(FIELD.flags, flags.reduce((all, [on, flag]) => on ? all | flag : all, 0));
  set(FIELD.processors, Math.max(1, Math.floor(config.cpuCount ?? 1)));
  set(FIELD.mostTasks, config.mostTasks ?? 0);
  set(FIELD.kernelPages, config.kernelMaxPages ?? DEFAULT_KERNEL_MAX_PAGES);
  set(FIELD.metadataBytes, config.rootfsMetadataBytes ?? 0);
  if (image !== undefined) set(FIELD.imageLength, image.length);
  // An image of another length has another digest, too.
  const words = digest === undefined ? [] : sha256Words(digest);
  words.forEach((word, index) => view.setUint32(8 * FIELD.imageDigest + 4 * index, word, true));
  if (build !== undefined) set(FIELD.buildSeed, build.seed, build.epochSeconds);
  globalThis.crypto.getRandomValues(record.subarray(8 * FIELD.exchangeNonce, 8 * FIELD.exchangeNonce + 8));
  if (memoryGroups !== undefined) set(FIELD.groupBytes, memoryGroups.totalBytes, memoryGroups.maximumGroups);
  set(FIELD.sound, config.sound ?? PcmTransportMode.Silent);
  if (contract !== null) record.set(contract, 8 * FIELD.programContract);
  return record;
}
