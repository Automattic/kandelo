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
 * fork child or thread must receive them too. A program's compiled module
 * holds the libraries it was linked against that this worker found, and the
 * large ones its processes reported. Nothing else holds an image beyond the
 * module cache's bounded retention window.
 */
import { LOADER3_LIBRARY_PATH } from "./generated/program-extensions";
import { createLibraryImage, libraryFacts, type LibraryImage } from "./library-image";
import { processMetadataText, type ProcessMetadataEntry } from "./process-metadata-entry";
import { releaseBytes } from "./program-bytes";
import { sharedMemoryProgramPath } from "./shared-memory-program";
import { answerLibraryRead, decodeLibraryFacts } from "./library-facts";
import type { LoaderVersion } from "./program-extensions";
import { programFacts, type LibraryRead } from "./program-facts";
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
  /** A copy of the file, in a buffer of its own that the caller may release. */
  read(path: string): Promise<Uint8Array<ArrayBuffer> | null>;
  /** Let the kernel admit the installed translation of the library with this
   * SHA-256 for memory groups. Answers the translation's own SHA-256. */
  admitTranslation(digest: Uint8Array): Promise<Uint8Array | undefined>;
}

export interface Launch {
  readonly path: string;
  readonly envp: readonly ProcessMetadataEntry[];
}

/** A library whose dependencies are looked for. */
interface Needer {
  readonly directory: string;
  /** Its run path, then that of the library that needs it, and so on. */
  readonly runPath: readonly string[];
}

const directoryOf = (path: string): string => path.slice(0, path.lastIndexOf("/"));

/** Both separators libc accepts. */
const directories = (list: string): string[] => list.split(/[:\n]/);

/** The directories of the run path in `file`. */
const runPathOf = (file: string, runPath: readonly string[]): string[] =>
  runPath.flatMap(directories).map((directory) =>
    directory.replace(/\$ORIGIN|\$\{ORIGIN\}/g, () => directoryOf(file)));

/** Images by file version, and the compilations in progress. */
class Images {
  readonly live = new Map<number, WeakRef<LibraryImage>>();
  readonly pending = new Map<number, Promise<LibraryImage>>();

  get(version: number): LibraryImage | undefined {
    return this.live.get(version)?.deref();
  }

  all(): LibraryImage[] {
    const images: LibraryImage[] = [];
    for (const [version, reference] of this.live) {
      const image = reference.deref();
      if (image) images.push(image);
      else this.live.delete(version);
    }
    return images;
  }
}

/** Off this thread, which serves every process's calls. */
const sha256 = async (bytes: Uint8Array): Promise<Uint8Array> =>
  new Uint8Array(await crypto.subtle.digest("SHA-256", bytes as Uint8Array<ArrayBuffer>));

const sameBytes = (left: Uint8Array, right: Uint8Array | undefined): boolean =>
  left.length === right?.length && left.every((byte, index) => byte === right[index]);

/** Up to 128 MiB of libraries stay for 30 seconds after their last user. */
const RETENTION = { maxBytes: 128 * 1024 * 1024, idleMs: 30_000 };

/**
 * A reported library this large stays compiled as long as the module of the
 * program that reported it, whatever `RETENTION` allows.
 *
 * WHY: `prepare` does not know what a program opens with dlopen, or a program
 * whose name is a symbolic link to where its run path starts. LLVM's
 * libraries of 120 and 222 MB do not fit in the window, so a build compiled
 * them again for most files.
 */
const LARGE_BYTES = 16 * 1024 * 1024;

export class SharedLibraries {
  readonly #modules = new WasmModuleCache({ retention: RETENTION });
  readonly #ordinary = new Images();
  /** Libraries translated for memory groups, by the version of the ordinary
   * file a program names. A group runs only translated code. */
  readonly #grouped = new Images();
  /** Keeps an image exactly as long as its compiled module. */
  readonly #imageOfModule = new WeakMap<WebAssembly.Module, LibraryImage>();
  /** The images of each program's last launch, which hold until it starts
   * even a library too large to retain. */
  readonly #prepared = new WeakMap<WebAssembly.Module, readonly LibraryImage[]>();
  /** The large libraries each program's processes reported, by path. */
  readonly #reported = new WeakMap<WebAssembly.Module, Map<string, LibraryImage>>();
  #compiles = 0;

  constructor(
    private readonly files: LibraryFiles,
    /** What the reader says of a library to a loader of this version. */
    private readonly reader: (library: Uint8Array, loader: LoaderVersion) => LibraryRead,
    /** [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] What to compile in place
     * of a library, as in the module cache (`WasmModuleCacheOptions`). */
    private readonly rewrite?: (library: ArrayBuffer, ptrWidth: 4 | 8) => Promise<ArrayBuffer | undefined>,
  ) {}

  /**
   * Have the libraries `program` was linked against, and theirs, compiled.
   * `launch` is the file it runs from and its environment.
   *
   * This searches as libc/glue/dlopen.c does, except that `$ORIGIN` is the
   * directory of the name the program was started by, which can be a symbolic
   * link, and that relative directories are skipped. A library this misses or
   * gets wrong costs only time: the process still finds its own.
   *
   * WHY run paths and `LD_LIBRARY_PATH`: rustc and clang find their compiler
   * libraries of over 200 MB that way. A build starts many of them at once,
   * and each read and compiled the library itself, which took 1.4 GB for
   * every rustc.
   */
  async prepare(
    program: WebAssembly.Module, grouped = false, launch: Launch = { path: "", envp: [] },
  ): Promise<void> {
    const { loader, linked, runPath } = programFacts(program);
    if (loader !== 3) return;
    const environment = launch.envp.map(processMetadataText).find((entry) => entry.startsWith("LD_LIBRARY_PATH="));
    const first = directories(environment?.slice("LD_LIBRARY_PATH=".length) ?? "");
    const last = [...runPathOf(launch.path, runPath), ...LOADER3_LIBRARY_PATH.split(":")];
    const queue: { name: string; by?: Needer }[] = linked.map((name) => ({ name }));
    const seen = new Set<string>();
    const images: LibraryImage[] = [];
    this.#prepared.set(program, images);
    for (const { name, by } of queue) {
      if (seen.has(name)) continue;
      seen.add(name);
      const paths = name.includes("/") ? [name] : [
        ...(by ? [by.directory] : []), ...first, ...(by?.runPath ?? []), ...last,
      ].filter((directory) => directory.startsWith("/")).map((directory) => `${directory}/${name}`);
      for (const path of new Set(paths)) {
        const image = await this.#compiled(path, grouped);
        if (!image) continue;
        images.push(image);
        const { neededDynlibs, runPath } = libraryFacts(image).metadata;
        const needer = {
          directory: directoryOf(path),
          runPath: [...runPathOf(path, runPath), ...(by?.runPath ?? [])],
        };
        queue.push(...neededDynlibs.map((dependency) => ({ name: dependency, by: needer })));
        break;
      }
    }
  }

  /** The image of the library at `path`, compiled if necessary. */
  async #compiled(path: string, grouped: boolean): Promise<LibraryImage | undefined> {
    const images = grouped ? this.#grouped : this.#ordinary;
    const version = await this.files.version(path);
    const live = images.get(version);
    if (live) return live;
    const pending = images.pending.get(version);
    if (pending) return pending.catch(() => undefined);
    const compilation = (async () => {
      const bytes = await this.files.read(path);
      if (!bytes) throw new Error("no such library");
      // A file whose content arrives on first use has a version only now.
      const read = await this.files.version(path);
      if (!read || (version && read !== version)) throw new Error("the library has no stable content");
      const known = images.get(read);
      if (known) return known;
      const code = grouped ? await this.#translation(bytes) : bytes;
      const described = this.reader(code, 3);
      this.#compiles += 1;
      const [module, digest] = await Promise.all([
        grouped ? WebAssembly.compile(code) : this.#compile(code, decodeLibraryFacts(described.facts).ptrWidth),
        sha256(code),
      ]);
      const image = createLibraryImage(read, module, code, described, digest);
      releaseBytes(bytes.buffer);
      if (code !== bytes) releaseBytes(code.buffer);
      this.#hold(image, images);
      return image;
    })();
    if (version) {
      images.pending.set(version, compilation);
      const settled = () => { images.pending.delete(version); };
      compilation.then(settled, settled);
    }
    // libc opens the same file and reports what is wrong with it.
    return compilation.catch(() => undefined);
  }

  /** Compile a library for ordinary processes. Code for memory groups has
   * safe points of its own. */
  async #compile(library: Uint8Array<ArrayBuffer>, ptrWidth: 4 | 8): Promise<WebAssembly.Module> {
    if (!this.rewrite) return WebAssembly.compile(library);
    const copy = library.slice().buffer;
    const checked = await this.rewrite(copy, ptrWidth);
    releaseBytes(copy);
    if (!checked) return WebAssembly.compile(library);
    try {
      return await WebAssembly.compile(checked);
    } finally {
      releaseBytes(checked);
    }
  }

  /** The bytes a memory group runs instead of `library`. */
  async #translation(library: Uint8Array): Promise<Uint8Array<ArrayBuffer>> {
    const digest = await sha256(library);
    const admitted = await this.files.admitTranslation(digest);
    const bytes = admitted && await this.files.read(
      sharedMemoryProgramPath([...digest].map((byte) => byte.toString(16).padStart(2, "0")).join("")));
    if (!bytes || !sameBytes(await sha256(bytes), admitted)) {
      throw new Error("the library has no admitted translation");
    }
    return bytes;
  }

  #hold(image: LibraryImage, images: Images): void {
    images.live.set(image.version, new WeakRef(image));
    this.#imageOfModule.set(image.module, image);
    this.#modules.adopt(`${images === this.#grouped ? "grouped" : "library"}:${image.version}`, image.module, image.bytes.byteLength);
  }

  /**
   * The images a new process that runs `program` receives. Which libraries
   * it will load is not known yet, so it gets all of them.
   */
  forProgram(program: WebAssembly.Module, grouped = false): readonly LibraryImage[] {
    if (programFacts(program).loader !== 3) return [];
    return (grouped ? this.#grouped : this.#ordinary).all();
  }

  /** The images a fork child of a process that holds `inherited` receives. */
  forFork(
    program: WebAssembly.Module, inherited: readonly LibraryImage[], grouped = false,
  ): readonly LibraryImage[] {
    return [...new Set([...inherited, ...this.forProgram(program, grouped)])];
  }

  /** A process that held `images` ended or replaced its program. */
  released(images: readonly LibraryImage[]): void {
    for (const { module } of images) this.#modules.released(module);
  }

  /**
   * Take the libraries a Worker compiles. A report can arrive after the
   * Worker's process record is gone, so this listens to the Worker itself.
   * `own` gives an image to the Worker's process: its later threads and fork
   * children load the same library, and what it compiled is its own to use.
   * In a memory group it is what this host compiled for it. It answers the
   * program that process runs, if it still does.
   */
  listen(
    worker: { on(event: "message", handler: (message: unknown) => void): unknown },
    own?: (image: LibraryImage) => WebAssembly.Module | undefined,
  ): void {
    worker.on("message", (raw) => {
      const message = raw as WorkerToHostMessage;
      if (message.type === "library_read") return answerLibraryRead(message, this.reader);
      if (message.type !== "library_compiled" && message.type !== "library_requested") return;
      let program: WebAssembly.Module | undefined;
      if (message.type === "library_compiled") {
        program = own?.(message.image);
        const received = new Int32Array(message.received);
        Atomics.store(received, 0, 1);
        Atomics.notify(received, 0);
      }
      const shared = message.type === "library_compiled"
        ? this.report(message.path, message.image, program)
        : this.requested(message.path).then((image) => { if (image) own?.(image); });
      shared.catch((error: unknown) => {
        // The program is not affected; later launches compile the file again.
        console.warn(`[kernel-worker] cannot share the library ${message.path}:`, error);
      });
    });
  }

  /** Share `image`, which a process of `program` compiled, if it holds the
   * content of the file at `path`. */
  async report(path: string, image: LibraryImage, program?: WebAssembly.Module): Promise<void> {
    this.#compiles += 1;
    const { version } = image;
    if (!this.#ordinary.get(version)) {
      if (await this.files.version(path) !== version) return;
      const bytes = await this.files.read(path);
      if (!bytes) return;
      const digest = await sha256(bytes);
      releaseBytes(bytes.buffer);
      if (await this.files.version(path) !== version) return;
      if (!sameBytes(digest, image.templateId)) return;
      if (!this.#ordinary.get(version)) this.#hold(image, this.#ordinary);
    }
    if (!program || image.bytes.byteLength < LARGE_BYTES) return;
    let reported = this.#reported.get(program);
    if (!reported) this.#reported.set(program, reported = new Map());
    reported.set(path, this.#ordinary.get(version)!);
  }

  /** Share the library at `path`, which a program in a memory group opened. */
  requested(path: string): Promise<LibraryImage | undefined> {
    return this.#compiled(path, true);
  }

  stats(): SharedLibraryStats {
    return { compiles: this.#compiles, live: this.#ordinary.all().length + this.#grouped.all().length };
  }

  /** Forget every library, e.g. when the kernel is destroyed. */
  clear(): void {
    this.#ordinary.live.clear();
    this.#grouped.live.clear();
    this.#modules.clear();
  }
}
