/**
 * The kernel worker's compiled shared libraries.
 *
 * Every program that loads a library gets the same `LibraryImage`
 * (library-image.ts), so an engine holds one compiled copy of each library
 * file however many processes use it.
 *
 * The libraries a program was linked against are compiled here before the
 * program starts, so programs that start together wait for one compilation.
 * This only predicts what libc will load. libc still looks for, opens and
 * binds every library itself, and a process that finds no image reads and
 * compiles the file and reports the result here, for later launches.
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
import { decodeDynamicLibraries } from "./dylink";
import { LOADER3_LIBRARY_PATH } from "./generated/program-extensions";
import { createLibraryImage, libraryFacts, type LibraryImage } from "./library-image";
import type { ProgramBytes } from "./program-bytes";
import { programLoaderVersion } from "./program-extensions";
import { WasmModuleCache } from "./wasm-module-cache";
import type { WorkerToHostMessage } from "./worker-protocol";

export interface SharedLibraryStats {
  /** Library compilations, here and reported by processes. */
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

/** Off this thread, which serves every process's calls. */
const sha256 = async (bytes: Uint8Array): Promise<Uint8Array> =>
  new Uint8Array(await crypto.subtle.digest("SHA-256", bytes as Uint8Array<ArrayBuffer>));

/** Up to 128 MiB of libraries stay for 30 seconds after their last user. */
const RETENTION = { maxBytes: 128 * 1024 * 1024, idleMs: 30_000 };

export class SharedLibraries {
  readonly #modules = new WasmModuleCache({ retention: RETENTION });
  readonly #images = new Map<number, WeakRef<LibraryImage>>();
  /** Keeps an image exactly as long as its compiled module. */
  readonly #imageOfModule = new WeakMap<WebAssembly.Module, LibraryImage>();
  /** What each program was linked against. */
  readonly #needed = new WeakMap<WebAssembly.Module, readonly string[]>();
  /** The images of each program's last launch, which hold until it starts
   * even a library too large to retain. */
  readonly #prepared = new WeakMap<WebAssembly.Module, readonly LibraryImage[]>();
  readonly #pending = new Map<number, Promise<LibraryImage>>();
  #compiles = 0;

  constructor(
    private readonly files: LibraryFiles,
    /** [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] What to compile in place
     * of a library, as in the module cache (`WasmModuleCacheOptions`). */
    private readonly rewrite?: (library: ArrayBuffer) => Promise<ArrayBuffer | undefined>,
  ) {}

  /** Have the libraries `program` was linked against, and theirs, compiled. */
  async prepare(program: WebAssembly.Module, bytes: ProgramBytes): Promise<void> {
    if (programLoaderVersion(program) !== 3) return;
    let needed = this.#needed.get(program);
    if (!needed) this.#needed.set(program, needed = decodeDynamicLibraries(new Uint8Array(bytes)));
    const queue = needed.map((name) => ({ name, beside: "" }));
    const seen = new Set<string>();
    const images: LibraryImage[] = [];
    this.#prepared.set(program, images);
    for (const { name, beside } of queue) {
      if (seen.has(name)) continue;
      seen.add(name);
      // The search of libc/glue/dlopen.c, without the process's environment
      // and the program's run path.
      const paths = name.includes("/") ? [name]
        : [...(beside ? [beside] : []), ...LOADER3_LIBRARY_PATH.split(":").map((path) => `${path}/`)]
          .map((directory) => directory + name);
      for (const path of paths) {
        const image = await this.#compiled(path);
        if (!image) continue;
        images.push(image);
        queue.push(...libraryFacts(image).metadata.neededDynlibs.map((dependency) =>
          ({ name: dependency, beside: path.slice(0, path.lastIndexOf("/") + 1) })));
        break;
      }
    }
  }

  /** The image of the library at `path`, compiled if necessary. */
  async #compiled(path: string): Promise<LibraryImage | undefined> {
    const version = await this.files.version(path);
    const live = this.#images.get(version)?.deref();
    if (live) return live;
    const pending = this.#pending.get(version);
    if (pending) return pending.catch(() => undefined);
    const compilation = (async () => {
      const bytes = await this.files.read(path);
      if (!bytes) throw new Error("no such library");
      // A file whose content arrives on first use has a version only now.
      const read = await this.files.version(path);
      if (!read || (version && read !== version)) throw new Error("the library has no stable content");
      const known = this.#images.get(read)?.deref();
      if (known) return known;
      this.#compiles += 1;
      const [module, digest] = await Promise.all([this.#compile(bytes), sha256(bytes)]);
      const image = createLibraryImage(read, module, bytes as Uint8Array<ArrayBuffer>, digest);
      this.#hold(image);
      return image;
    })();
    if (version) {
      this.#pending.set(version, compilation);
      const settled = () => { this.#pending.delete(version); };
      compilation.then(settled, settled);
    }
    // libc opens the same file and reports what is wrong with it.
    return compilation.catch(() => undefined);
  }

  async #compile(library: Uint8Array): Promise<WebAssembly.Module> {
    const checked = await this.rewrite?.(library.slice().buffer);
    return WebAssembly.compile(checked ?? library as Uint8Array<ArrayBuffer>);
  }

  #hold(image: LibraryImage): void {
    this.#images.set(image.version, new WeakRef(image));
    this.#imageOfModule.set(image.module, image);
    this.#modules.adopt(`library:${image.version}`, image.module, image.bytes.byteLength);
  }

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
    const digest = await sha256(bytes);
    if (!digest.every((byte, index) => byte === image.templateId[index])) return;
    if (this.#images.get(version)?.deref()) return;
    this.#hold(image);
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
