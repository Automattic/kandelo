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
import { computeForkModuleTemplateIdSync } from "./fork-module-state";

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
  /** Where the `kandelo.dynsym.v1` section's content lies in the bytes. */
  readonly index: { readonly offset: number; readonly length: number };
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
  /** The fork archive's name for these bytes: their SHA-256. */
  readonly templateId: Uint8Array;
}

/**
 * `LibraryFacts` as its JSON holds them.
 *
 * WHY not the facts themselves: each function import repeats its `imports`
 * entry and carries a whole signature, though a library uses few different
 * ones. Every thread of a GTK program decodes the facts of about 20 libraries
 * and keeps them while it lives, and three quarters of those 6 MB were these
 * repeats.
 */
interface EncodedFacts extends Omit<LibraryFacts, "functionImports"> {
  readonly signatures: readonly WasmFunctionSignature[];
  /** The place in `signatures` of each function in `imports`, in order. */
  readonly functionSignatures: readonly number[];
}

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
  const text = new TextEncoder().encode(JSON.stringify(encoded, (_key, value: unknown) =>
    value instanceof Set ? [...value] : value));
  const shared = new SharedArrayBuffer(text.byteLength);
  new Uint8Array(shared).set(text);
  return shared;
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

/** Describe a library this realm compiled so that others can map it. */
export function createLibraryImage(
  version: number, module: WebAssembly.Module, bytes: Uint8Array<ArrayBuffer>,
  digest: Uint8Array = computeForkModuleTemplateIdSync(bytes),
): LibraryImage {
  const shared = new SharedArrayBuffer(bytes.byteLength);
  new Uint8Array(shared).set(bytes);
  return {
    version,
    module,
    bytes: shared,
    encodedFacts: encodeFacts(describeLibrary(bytes)),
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
