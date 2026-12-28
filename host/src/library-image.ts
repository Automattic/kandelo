/**
 * A shared library the host holds compiled, and the images a Worker received.
 *
 * WHY TypeScript: only the JavaScript host can hold a `WebAssembly.Module`,
 * and only `postMessage` gives one to another Worker. libc decides which
 * library a program loads and names it by the kernel's file version
 * (docs/program-extensions.md, side module mapping version 3).
 */
import type {
  DecodedWasmExportDescriptor,
  DecodedWasmImportDescriptor,
  WasmFunctionImportType,
  WasmFunctionSignature,
} from "./constants";
import { describeLibrary, type DylinkMetadata } from "./dylink";
import { encodeLibraryMetadata } from "./guest-library-metadata";
import { computeForkModuleTemplateIdSync } from "./fork-module-state";
import { registerDecodedWasmModuleReflection } from "./wasm-module-reflection";

/** What the loader reads from a library's bytes. */
export interface LibraryFacts {
  readonly ptrWidth: 4 | 8;
  readonly metadata: DylinkMetadata;
  readonly imports: readonly DecodedWasmImportDescriptor[];
  readonly exports: readonly DecodedWasmExportDescriptor[];
  readonly functionImports: readonly WasmFunctionImportType[];
  readonly definedFunctionExports: ReadonlySet<string>;
  readonly declaredAbi: number | null;
  readonly forkContractFailures: readonly string[];
}

export interface LibraryImage {
  /** The kernel's name for the file content, unique within one kernel. */
  readonly version: number;
  readonly module: WebAssembly.Module;
  readonly bytes: SharedArrayBuffer;
  /**
   * `LibraryFacts` as JSON (`EncodedFacts`). A launch message carries every live image, and
   * most programs use few of them, so the facts travel as one shared buffer
   * and are decoded on first use.
   */
  readonly encodedFacts: SharedArrayBuffer;
  readonly ptrWidth: 4 | 8;
  /**
   * What libc reads before it maps the library (`encodeLibraryMetadata`), or
   * undefined for a library with too many imports.
   *
   * WHY here: every program that loads a library asks for the same bytes.
   * Making them from the facts left 8 MB of garbage in a GTK program.
   */
  readonly loaderMetadata: SharedArrayBuffer | undefined;
  /** The fork archive's name for these bytes: their SHA-256. */
  readonly templateId: Uint8Array;
}

/**
 * `LibraryFacts` as its JSON holds them.
 *
 * WHY not the facts themselves: each function import repeats its `imports`
 * entry and carries a whole signature, though a library uses few different
 * ones. Every thread of a GTK program decodes the facts of about 20 libraries,
 * and three quarters of those 6 MB were these repeats.
 */
interface EncodedFacts extends Omit<LibraryFacts, "functionImports"> {
  readonly signatures: readonly WasmFunctionSignature[];
  /** The place in `signatures` of each function in `imports`, in order. */
  readonly functionSignatures: readonly number[];
}

const sharedCopy = (bytes: Uint8Array): SharedArrayBuffer => {
  const shared = new SharedArrayBuffer(bytes.byteLength);
  new Uint8Array(shared).set(bytes);
  return shared;
};

const encodeFacts = ({ functionImports, ...facts }: LibraryFacts): SharedArrayBuffer => {
  const places = new Map<string, number>();
  const signatures: WasmFunctionSignature[] = [];
  const functionSignatures = functionImports.map(({ signature }) => {
    const key = JSON.stringify(signature);
    let place = places.get(key);
    if (place === undefined) {
      places.set(key, place = signatures.length);
      signatures.push(signature);
    }
    return place;
  });
  const encoded: EncodedFacts = { ...facts, signatures, functionSignatures };
  return sharedCopy(new TextEncoder().encode(JSON.stringify(encoded, (_key, value: unknown) =>
    value instanceof Set ? [...value] : value)));
};

const decodeFunctionImports = (
  { imports, signatures, functionSignatures }: EncodedFacts,
): readonly WasmFunctionImportType[] => {
  const functionImports: WasmFunctionImportType[] = [];
  imports.forEach(({ module, name, kind }, importOrdinal) => {
    if (kind !== "function") return;
    const functionIndex = functionImports.length;
    const signature = signatures[functionSignatures[functionIndex]!]!;
    functionImports.push({ module, name, importOrdinal, functionIndex, signature });
  });
  return functionImports;
};

const decodedFacts = new WeakMap<SharedArrayBuffer, LibraryFacts>();

export function libraryFacts(image: LibraryImage): LibraryFacts {
  let facts = decodedFacts.get(image.encodedFacts);
  if (!facts) {
    // [RUNTIME-WORKAROUND: CHROMIUM-TEXTDECODER-REJECTS-SHARED-VIEWS] Decode
    // a copy.
    const { signatures, functionSignatures, ...parsed } =
      JSON.parse(new TextDecoder().decode(new Uint8Array(image.encodedFacts).slice()));
    facts = {
      ...parsed,
      functionImports: decodeFunctionImports({ ...parsed, signatures, functionSignatures }),
      metadata: {
        ...parsed.metadata,
        tlsExports: new Set(parsed.metadata.tlsExports),
        weakImports: new Set(parsed.metadata.weakImports),
      },
      definedFunctionExports: new Set(parsed.definedFunctionExports),
    } as LibraryFacts;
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

/**
 * Answer what a library's module imports and exports from its decoded facts.
 *
 * WHY a function of its own: the closure lives as long as the image, which is
 * as long as this Worker, and an engine keeps everything the scope it was made
 * in shares with other closures. Made in the loader, it kept the program's
 * exports. On WebKit a Worker ends only once its instances are collected
 * (wasm-instance-retention.ts), so none that loaded a library ever ended, and
 * `fork` failed with ENOMEM after about thirty of them.
 */
export function registerLibraryImageReflection(image: LibraryImage): void {
  registerDecodedWasmModuleReflection(image.module, () => libraryFacts(image));
}

/** Describe a library this realm compiled so that others can map it. */
export function createLibraryImage(
  version: number, module: WebAssembly.Module, bytes: Uint8Array<ArrayBuffer>,
  digest: Uint8Array = computeForkModuleTemplateIdSync(bytes),
): LibraryImage {
  const { facts, index } = describeLibrary(bytes);
  // Only loader version 3 maps an image.
  const metadata = encodeLibraryMetadata(facts.metadata, facts.imports, index, 3);
  return {
    version,
    module,
    bytes: sharedCopy(bytes),
    encodedFacts: encodeFacts(facts),
    ptrWidth: facts.ptrWidth,
    loaderMetadata: metadata && sharedCopy(metadata),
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

export const libraryImageByVersion = (version: number): LibraryImage | undefined =>
  byVersion.get(version);

export const libraryImageByTemplateId = (id: Uint8Array): LibraryImage | undefined =>
  byTemplateId.get(idKey(id));

/** The image that a view of module bytes belongs to, when it is one. */
export const libraryImageOf = (bytes: ArrayBufferView): LibraryImage | undefined =>
  byBytes.get(bytes.buffer);

/** Module bytes the caller may keep. An image never changes, so only other
 * bytes are copied. */
export function ownedModuleBytes(bytes: Readonly<Uint8Array>): Uint8Array {
  return libraryImageOf(bytes) ? bytes as Uint8Array : bytes.slice();
}
