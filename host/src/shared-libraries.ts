/**
 * The kernel worker's compiled shared libraries.
 *
 * Every program that loads a library gets the same `LibraryImage`
 * (library-image.ts), so an engine holds one compiled copy of each library
 * file however many processes use it. A process that finds no image reads and
 * compiles the file itself and reports the result here, for later launches.
 * Two processes that open a new library at the same moment can each compile
 * it; the first report wins.
 *
 * A report names a file, and the program chose that name. Other users'
 * programs will run the module as that file, so this worker reads the file
 * itself and takes the module only if it was compiled from the same bytes.
 *
 * Lifetime. A process record holds the images its Worker received, because a
 * fork child or thread must receive them too. Nothing else holds an image
 * beyond the module cache's bounded retention window.
 */
import type { LibraryImage } from "./library-image";
import { programLoaderVersion } from "./program-extensions";
import { WasmModuleCache } from "./wasm-module-cache";
import type { WorkerToHostMessage } from "./worker-protocol";

export interface SharedLibraryStats {
  /** Library compilations processes reported. */
  readonly compiles: number;
  /** Libraries a new program would receive now. */
  readonly live: number;
}

/** How this worker reads the machine's files, whoever may read them. */
export interface LibraryFiles {
  /** The kernel's version of a file everyone may read, or 0. */
  version(path: string): Promise<number>;
  read(path: string): Promise<Uint8Array | null>;
}

/** Up to 128 MiB of libraries stay for 30 seconds after their last user. */
const RETENTION = { maxBytes: 128 * 1024 * 1024, idleMs: 30_000 };

export class SharedLibraries {
  readonly #modules = new WasmModuleCache({ retention: RETENTION });
  readonly #images = new Map<number, WeakRef<LibraryImage>>();
  /** Keeps an image exactly as long as its compiled module. */
  readonly #imageOfModule = new WeakMap<WebAssembly.Module, LibraryImage>();
  #compiles = 0;

  constructor(private readonly files: LibraryFiles) {}

  /**
   * The images a new process that runs `program` receives. Which libraries
   * it will load is not known yet, so it gets all of them.
   */
  forProgram(program: WebAssembly.Module): readonly LibraryImage[] {
    if (programLoaderVersion(program) !== 3) return [];
    return this.#live();
  }

  /** The images a fork child of a process that holds `inherited` receives. */
  forFork(program: WebAssembly.Module, inherited: readonly LibraryImage[]): readonly LibraryImage[] {
    return [...new Set([...inherited, ...this.forProgram(program)])];
  }

  /** A process that held `images` ended or replaced its program. */
  released(images: readonly LibraryImage[]): void {
    for (const { module } of images) this.#modules.released(module);
  }

  /**
   * Take the libraries a Worker compiles. A report can arrive after the
   * Worker's process record is gone, so this listens to the Worker itself.
   */
  listen(worker: { on(event: "message", handler: (message: unknown) => void): unknown }): void {
    worker.on("message", (raw) => {
      const message = raw as WorkerToHostMessage;
      if (message.type !== "library_compiled") return;
      this.report(message.path, message.image).catch((error: unknown) => {
        // The program is not affected; later launches compile the file again.
        console.warn(`[kernel-worker] cannot share the library ${message.path}:`, error);
      });
    });
  }

  /** Share `image` if it holds the content of the file at `path`. */
  async report(path: string, image: LibraryImage): Promise<void> {
    this.#compiles += 1;
    const { version } = image;
    if (this.#images.get(version)?.deref() || await this.files.version(path) !== version) return;
    const bytes = await this.files.read(path);
    if (!bytes || await this.files.version(path) !== version) return;
    const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes as Uint8Array<ArrayBuffer>));
    if (!digest.every((byte, index) => byte === image.templateId[index])) return;
    if (this.#images.get(version)?.deref()) return;
    this.#images.set(image.version, new WeakRef(image));
    this.#imageOfModule.set(image.module, image);
    this.#modules.adopt(`library:${image.version}`, image.module, image.bytes.byteLength);
  }

  stats(): SharedLibraryStats {
    return { compiles: this.#compiles, live: this.#live().length };
  }

  /** Forget every library, e.g. when the kernel is destroyed. */
  clear(): void {
    this.#images.clear();
    this.#modules.clear();
  }

  #live(): LibraryImage[] {
    const live: LibraryImage[] = [];
    for (const [version, reference] of this.#images) {
      const image = reference.deref();
      if (image) live.push(image);
      else this.#images.delete(version);
    }
    return live;
  }
}
