/** What the saved computer specs do in the page. */
import { BrowserComputer, type BrowserMachineOptions, type BrowserMachineStartOptions, internals, browserOptions } from "../../../../host/src/owner/browser/computer";

type KernelOptions = BrowserMachineOptions;
type Start = Partial<BrowserMachineStartOptions> & { mustExist?: boolean };
export type Fault = { fault: string; close?: "refuse" };

const faultWorker = new URL("./saved-computer-fault-worker.ts", import.meta.url).href;
export const text = (bytes: Uint8Array | null) => bytes === null ? null : new TextDecoder().decode(bytes);

export const diskDirectory = async () =>
  (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay", { create: true });

export async function put(name: string, content: BlobPart): Promise<FileSystemFileHandle> {
  const file = await (await diskDirectory()).getFileHandle(name, { create: true });
  const writer = await file.createWritable();
  await writer.write(content as FileSystemWriteChunkType);
  await writer.close();
  return file;
}

const bytes = async (path: string) => (await fetch(path)).arrayBuffer();

/** Put the image beside where the disk of a new computer will be. */
export async function newComputer(prefix: string): Promise<string> {
  const name = `${prefix}-${crypto.randomUUID()}`;
  await put(`${name}.base`, await bytes("/saved-computer.kandelo-disk"));
  return name;
}

/** What the storage of a kernel with a fault did. */
export class Events {
  readonly all: { event: string; file: string }[] = [];
  #waiting: { event: string; resolve(): void }[] = [];
  observe = (diagnostic: { source?: string; message: string }) => {
    if (diagnostic.source !== "storage fault") return;
    const event = JSON.parse(diagnostic.message) as { event: string; file: string };
    this.all.push(event);
    this.#waiting.filter(waiting => waiting.event === event.event).forEach(waiting => waiting.resolve());
  };
  until(event: string): Promise<void> {
    if (this.all.some(seen => seen.event === event)) return Promise.resolve();
    return new Promise(resolve => { this.#waiting.push({ event, resolve }); });
  }
  files(event: string): string[] {
    return this.all.filter(seen => seen.event === event).map(seen => seen.file.slice(seen.file.indexOf("."))).sort();
  }
}

/** Start the computer `name`. The caller destroys the kernel, also when this fails. */
export async function start(kernel: BrowserComputer, name: string, { mustExist, ...options }: Start = {}, fault?: Fault): Promise<void> {
  const NativeWorker = Worker;
  if (fault !== undefined) {
    const url = new URL(faultWorker);
    for (const [key, value] of Object.entries({ name, ...fault })) url.searchParams.set(key, value);
    globalThis.Worker = class extends NativeWorker {
      constructor(script: string | URL, workerOptions?: WorkerOptions) {
        super(String(script).includes("kernel-worker") ? url : script, workerOptions);
      }
    };
  }
  try {
    await internals(kernel).start({
      from: { file: await (await diskDirectory()).getFileHandle(`${name}.base`) },
      kernel: await bytes("/saved-computer-kernel.wasm"), savedComputer: { name, mustExist }, ...options,
    });
  } finally { globalThis.Worker = NativeWorker; }
}

export async function use<T>(name: string, run: (kernel: BrowserComputer) => Promise<T>, options: Start = {},
  kernelOptions: KernelOptions = {}): Promise<T> {
  const kernel = new BrowserComputer(...browserOptions({ memoryProfile: "constrained", ...kernelOptions }));
  try {
    await start(kernel, name, options);
    return await run(kernel);
  } finally { await kernel.destroy(); }
}

export async function guest(kernel: BrowserComputer, mode?: string): Promise<number> {
  const { exit } = await kernel.spawn("/bin/persistence-overwrite", ["persistence-overwrite", ...(mode === undefined ? [] : [mode])]);
  return exit;
}

export const failure = (run: Promise<unknown>) => run.then(() => "", error => String(error));
export { BrowserComputer, internals };
