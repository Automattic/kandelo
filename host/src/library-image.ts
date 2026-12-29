/**
 * A shared library the host holds compiled, and the images a Worker received.
 *
 * WHY TypeScript: only the JavaScript host can hold a `WebAssembly.Module`,
 * and only `postMessage` gives one to another Worker. libc decides which
 * library a program loads and names it by the kernel's file version
 * (docs/program-extensions.md, side module mapping version 3).
 */
import { decodeLibraryFacts, type LibraryFacts } from "./library-facts";
import { computeForkModuleTemplateIdSync } from "./fork-module-state";
import type { LibraryRead } from "./program-facts";
import { registerDecodedWasmModuleReflection } from "./wasm-module-reflection";

export interface LibraryImage {
  /** The kernel's name for the file content, unique within one kernel. */
  readonly version: number;
  readonly module: WebAssembly.Module;
  readonly bytes: SharedArrayBuffer;
  /**
   * `LibraryFacts` as the reader wrote them. A launch message carries every
   * live image, and most programs use few of them, so the facts travel as one
   * shared buffer and are decoded on first use.
   */
  readonly encodedFacts: SharedArrayBuffer;
  readonly ptrWidth: 4 | 8;
  /**
   * What libc reads before it maps the library, or undefined if it cannot be
   * mapped. The reader writes it once, for every program.
   */
  readonly loaderMetadata: SharedArrayBuffer | undefined;
  /** The name of these bytes in the kernel's list: their SHA-256. */
  readonly templateId: Uint8Array;
}

const sharedCopy = (bytes: Uint8Array): SharedArrayBuffer => {
  const shared = new SharedArrayBuffer(bytes.byteLength);
  new Uint8Array(shared).set(bytes);
  return shared;
};

const decodedFacts = new WeakMap<SharedArrayBuffer, LibraryFacts>();

export function libraryFacts(image: LibraryImage): LibraryFacts {
  let facts = decodedFacts.get(image.encodedFacts);
  if (!facts) {
    // [RUNTIME-WORKAROUND: CHROMIUM-TEXTDECODER-REJECTS-SHARED-VIEWS] Decode
    // a copy.
    facts = decodeLibraryFacts(new Uint8Array(image.encodedFacts).slice());
    decodedFacts.set(image.encodedFacts, facts);
  }
  return facts;
}

/**
 * Drop the decoded facts of a library that is loaded. Only a fork needs them
 * again, and then `libraryFacts` decodes them again.
 *
 * WHY: a thread keeps what it holds here for as long as it lives, and the
 * facts of a GTK program's libraries are 2 MB.
 */
export function releaseLibraryFacts(image: LibraryImage): void {
  decodedFacts.delete(image.encodedFacts);
}

/** As `registerLibraryReflection`, with facts that are decoded when needed. */
export function registerLibraryImageReflection(image: LibraryImage): void {
  registerDecodedWasmModuleReflection(image.module, () => libraryFacts(image));
}

/** Describe a library this realm compiled so that others can map it. `read` is
 * what the reader says of it to a loader of version 3, the only one that maps
 * an image. */
export function createLibraryImage(
  version: number, module: WebAssembly.Module, bytes: Uint8Array<ArrayBuffer>,
  { facts, record }: LibraryRead,
  digest: Uint8Array = computeForkModuleTemplateIdSync(bytes),
): LibraryImage {
  return {
    version,
    module,
    bytes: sharedCopy(bytes),
    encodedFacts: sharedCopy(facts),
    ptrWidth: decodeLibraryFacts(facts).ptrWidth,
    loaderMetadata: typeof record === "number" ? undefined : sharedCopy(record),
    templateId: digest,
  };
}

const byVersion = new Map<number, LibraryImage>();
const byTemplateId = new Map<string, LibraryImage>();
const byBytes = new WeakMap<ArrayBufferLike, LibraryImage>();

const idKey = (id: Uint8Array): string => id.join();

/** Make the images of a launch message, and only those, available to this
 * Worker's loader. Node runs one process after another in a Worker. */
export function installLibraryImages(images: readonly LibraryImage[] | undefined): void {
  byVersion.clear();
  byTemplateId.clear();
  for (const image of images ?? []) {
    byVersion.set(image.version, image);
    byTemplateId.set(idKey(image.templateId), image);
    byBytes.set(image.bytes, image);
  }
}

/** Images this Worker compiled that other threads of its process may lack. */
const unknownToThreads = new WeakSet<LibraryImage>();

/**
 * Let this Worker's loader use an image it just compiled, like those of its
 * launch message. `threaded` says that the process has, or had, other
 * threads: they were not given this image.
 *
 * WHY: without the image, the loader hashes the library's bytes and copies them
 * into the process's memory. For LLVM's 340 MB that takes seconds.
 */
export function installCompiledImage(image: LibraryImage, threaded: boolean): void {
  byVersion.set(image.version, image);
  byTemplateId.set(idKey(image.templateId), image);
  byBytes.set(image.bytes, image);
  if (threaded) unknownToThreads.add(image);
}

/** Whether these bytes belong to an image that every Worker of the process
 * holds, so that a record can name them by template ID alone. */
export function isImageOfEveryThread(bytes: ArrayBufferView): boolean {
  const image = libraryImageOf(bytes);
  return image !== undefined && !unknownToThreads.has(image);
}

export const libraryImageByVersion = (version: number): LibraryImage | undefined =>
  byVersion.get(version);

export const libraryImageByTemplateId = (id: Uint8Array): LibraryImage | undefined =>
  byTemplateId.get(idKey(id));

/** The image that a view of module bytes belongs to, when it is one. */
export const libraryImageOf = (bytes: ArrayBufferView): LibraryImage | undefined =>
  byBytes.get(bytes.buffer);

const digests = new WeakMap<ArrayBufferLike, Uint8Array>();

/** The SHA-256 of a library's bytes, which are a whole buffer that never
 * changes. It is computed once: 340 MB take seconds. */
export function digestOfModuleBytes(bytes: Readonly<Uint8Array>): Uint8Array {
  let digest = libraryImageOf(bytes)?.templateId ?? digests.get(bytes.buffer);
  if (digest === undefined) digests.set(bytes.buffer, digest = computeForkModuleTemplateIdSync(bytes));
  return digest;
}

/** Module bytes the caller may keep. An image never changes, so only other
 * bytes are copied. */
export function ownedModuleBytes(bytes: Readonly<Uint8Array>): Uint8Array {
  return libraryImageOf(bytes) ? bytes as Uint8Array : bytes.slice();
}
