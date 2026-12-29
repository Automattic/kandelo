import {
  PCM_CONTROL,
  PCM_CONTROL_BYTES,
  PCM_CONTROL_MAGIC,
  PCM_CONTROL_VERSION,
  PCM_PHYSICAL_CAPACITY_BYTES,
  PCM_DEVICE_FORMAT,
  PcmStreamState,
  pcmControlWords,
  pcmDataBytes,
  readProducerPosition,
  storeU32,
  writeConsumerPosition,
  writeSeqlockedU64,
  type PcmTransportDescriptor,
} from "../src/audio/pcm-transport";
import type { CentralizedKernelWorker } from "../src/kernel-worker";
import { MACHINE_REQUEST } from "../src/machine-request";

export interface PcmTransportTestOptions {
  activeCapacityBytes?: number;
  format?: number;
  sampleRate?: number;
  channels?: number;
  frameBytes?: number;
  fragmentBytes?: number;
  fragments?: number;
  state?: PcmStreamState;
  generation?: number;
  flags?: number;
}

export function createPcmTransport(
  options: PcmTransportTestOptions = {},
): PcmTransportDescriptor {
  const buffer = new SharedArrayBuffer(
    PCM_CONTROL_BYTES + PCM_PHYSICAL_CAPACITY_BYTES,
  );
  const descriptor: PcmTransportDescriptor = {
    buffer,
    controlOffset: 0,
    controlBytes: PCM_CONTROL_BYTES,
    dataOffset: PCM_CONTROL_BYTES,
    dataBytes: PCM_PHYSICAL_CAPACITY_BYTES,
  };
  const words = pcmControlWords(descriptor);
  storeU32(words, PCM_CONTROL.magic, PCM_CONTROL_MAGIC);
  storeU32(words, PCM_CONTROL.version, PCM_CONTROL_VERSION);
  storeU32(words, PCM_CONTROL.headerBytes, PCM_CONTROL_BYTES);
  storeU32(
    words,
    PCM_CONTROL.physicalCapacityBytes,
    PCM_PHYSICAL_CAPACITY_BYTES,
  );
  storeU32(
    words,
    PCM_CONTROL.activeCapacityBytes,
    options.activeCapacityBytes ?? 4096,
  );
  storeU32(words, PCM_CONTROL.format, options.format ?? PCM_DEVICE_FORMAT);
  storeU32(words, PCM_CONTROL.sampleRate, options.sampleRate ?? 48_000);
  storeU32(words, PCM_CONTROL.channels, options.channels ?? 2);
  storeU32(words, PCM_CONTROL.frameBytes, options.frameBytes ?? 4);
  storeU32(words, PCM_CONTROL.fragmentBytes, options.fragmentBytes ?? 512);
  storeU32(words, PCM_CONTROL.fragments, options.fragments ?? 8);
  storeU32(words, PCM_CONTROL.state, options.state ?? PcmStreamState.Running);
  storeU32(words, PCM_CONTROL.generation, options.generation ?? 1);
  storeU32(words, PCM_CONTROL.flags, options.flags ?? 0);
  return descriptor;
}

export function writeProducer(
  descriptor: PcmTransportDescriptor,
  value: bigint,
): void {
  const words = pcmControlWords(descriptor);
  writeSeqlockedU64(
    words,
    PCM_CONTROL.producerSeq,
    PCM_CONTROL.producerLo,
    PCM_CONTROL.producerHi,
    value,
  );
}

export function writeConsumer(
  descriptor: PcmTransportDescriptor,
  value: bigint,
): void {
  writeConsumerPosition(pcmControlWords(descriptor), value);
}

export function writeDiscard(
  descriptor: PcmTransportDescriptor,
  value: bigint,
): void {
  const words = pcmControlWords(descriptor);
  writeSeqlockedU64(
    words,
    PCM_CONTROL.discardSeq,
    PCM_CONTROL.discardLo,
    PCM_CONTROL.discardHi,
    value,
  );
}

export function writeRing(
  descriptor: PcmTransportDescriptor,
  absoluteOffset: bigint,
  bytes: Uint8Array,
  activeCapacityBytes: number,
): void {
  const ring = pcmDataBytes(descriptor);
  let at = Number(absoluteOffset % BigInt(activeCapacityBytes));
  for (const byte of bytes) {
    ring[at] = byte;
    at = (at + 1) % activeCapacityBytes;
  }
}

/**
 * Record what the sound device plays. It copies the ring behind the kernel's
 * producer cursor, and fails if it ever comes too late to see a byte.
 */
export function recordDevicePcm(
  descriptor: PcmTransportDescriptor,
): { finish(): Uint8Array } {
  const words = pcmControlWords(descriptor);
  const ring = pcmDataBytes(descriptor);
  const chunks: Uint8Array[] = [];
  let copied = readProducerPosition(words);
  let missed = 0n;
  const copy = () => {
    const end = readProducerPosition(words);
    const capacity = Atomics.load(words, PCM_CONTROL.activeCapacityBytes);
    if (end - copied > BigInt(capacity)) missed += end - copied;
    const chunk = new Uint8Array(Number(end - copied));
    for (let i = 0; i < chunk.byteLength; i++) {
      chunk[i] = ring[Number((copied + BigInt(i)) % BigInt(capacity))]!;
    }
    chunks.push(chunk);
    copied = end;
  };
  const timer = setInterval(copy, 5);
  return {
    finish: () => {
      clearInterval(timer);
      copy();
      if (missed > 0n) throw new Error(`the recording missed ${missed} bytes`);
      return new Uint8Array(Buffer.concat(chunks));
    },
  };
}

/** Whether all sound has been played within a second. */
export function soundEnds(kernel: CentralizedKernelWorker): Promise<boolean> {
  return kernel.requests.ask(MACHINE_REQUEST.soundEnd, "", [1000]).then(() => true, () => false);
}
