// Where the globals and tables that a module imports come from. A child gives
// each of its modules the same ones: a module may export what it imported, or
// use it to initialize its own, so this must be right before the module exists.
//
// WHY JavaScript: only the engine knows which Global or Table an import is,
// and only its host can give it to a module.

import type { ForkCore } from "./fork-core";
import type { ForkReferences } from "./fork-references";
import {
  WPK_FORK_GLOBAL_CATALOG_EXPORT_PREFIX,
  WPK_FORK_IMPORTED_GLOBALS_FLAG_MUTABLE,
  WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE,
  WPK_FORK_IMPORTED_GLOBALS_MAGIC,
  WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE,
  WPK_FORK_IMPORTED_GLOBALS_SECTION,
  WPK_FORK_IMPORTED_GLOBALS_VERSION,
  WPK_FORK_IMPORTED_TABLES_HEADER_SIZE,
  WPK_FORK_IMPORTED_TABLES_MAGIC,
  WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE,
  WPK_FORK_IMPORTED_TABLES_SECTION,
  WPK_FORK_IMPORTED_TABLES_VERSION,
  WPK_FORK_MODULE_STATE_GLOBAL_HEADER_SIZE,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_ANYREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I64,
  WPK_FORK_MODULE_STATE_RECORD_KIND_IMPORTED_GLOBAL_BINDINGS,
  WPK_FORK_MODULE_STATE_RECORD_KIND_IMPORTED_TABLE_BINDINGS,
  WPK_FORK_MODULE_STATE_RECORD_KIND_MUTABLE_GLOBAL,
  WPK_FORK_TABLE_CATALOG_EXPORT_PREFIX,
} from "../generated/abi";

/** A global or table that a module imports, with the number (`owner`) by which its fork state names it. */
interface ForkImport {
  readonly table: boolean;
  readonly module: string;
  readonly name: string;
  readonly owner: number;
  /** `WPK_FORK_MODULE_STATE_GLOBAL_TYPE_*`; of a table's elements. */
  readonly type: number;
  readonly mutable: boolean;
}

const SECTIONS = [
  {
    table: false,
    name: WPK_FORK_IMPORTED_GLOBALS_SECTION, magic: WPK_FORK_IMPORTED_GLOBALS_MAGIC,
    version: WPK_FORK_IMPORTED_GLOBALS_VERSION, header: WPK_FORK_IMPORTED_GLOBALS_HEADER_SIZE,
    record: WPK_FORK_IMPORTED_GLOBALS_RECORD_HEADER_SIZE,
  },
  {
    table: true,
    name: WPK_FORK_IMPORTED_TABLES_SECTION, magic: WPK_FORK_IMPORTED_TABLES_MAGIC,
    version: WPK_FORK_IMPORTED_TABLES_VERSION, header: WPK_FORK_IMPORTED_TABLES_HEADER_SIZE,
    record: WPK_FORK_IMPORTED_TABLES_RECORD_HEADER_SIZE,
  },
] as const;

/** The imports that the instrumenter lists in a module's two sections. */
export function readForkImports(module: WebAssembly.Module): readonly ForkImport[] {
  const imports: ForkImport[] = [];
  const text = new TextDecoder("utf-8", { fatal: true });
  for (const { table, name, magic, version, header, record } of SECTIONS) {
    const sections = WebAssembly.Module.customSections(module, name);
    if (sections.length !== 1) throw new Error(`expected one ${name} section, found ${sections.length}`);
    const bytes = new Uint8Array(sections[0]!);
    const view = new DataView(sections[0]!);
    const damaged = (): Error => new Error(`section ${name} is damaged`);
    if (bytes.length < header || magic.some((byte, index) => bytes[index] !== byte)) throw damaged();
    if (view.getUint16(4, true) !== version) {
      throw new Error(`section ${name} has version ${view.getUint16(4, true)}, expected ${version}`);
    }
    let at: number = header;
    for (let count = view.getUint32(8, true); count > 0; count--) {
      if (at + record > bytes.length) throw damaged();
      const [size, owner, , moduleBytes, nameBytes] = [0, 4, 8, 12, 16].map((offset) => view.getUint32(at + offset, true)) as
        [number, number, number, number, number];
      const names = at + record;
      if (owner === 0 || size !== record + moduleBytes + nameBytes || at + size > bytes.length) throw damaged();
      imports.push({
        table, owner, type: bytes[at + 8]!,
        mutable: table || (bytes[at + 9]! & WPK_FORK_IMPORTED_GLOBALS_FLAG_MUTABLE) !== 0,
        module: text.decode(bytes.subarray(names, names + moduleBytes)),
        name: text.decode(bytes.subarray(names + moduleBytes, at + size)),
      });
      at += size;
    }
    if (at !== bytes.length) throw damaged();
  }
  return imports;
}

/** The tables or globals that an instance exports under the numbers of its fork state. */
function* catalog(instance: WebAssembly.Instance, prefix: string): Iterable<[owner: number, value: WebAssembly.ExportValue]> {
  for (const name of Object.keys(instance.exports)) {
    if (name.startsWith(prefix)) yield [Number(name.slice(prefix.length)), instance.exports[name]!];
  }
}

export interface CatalogedTable {
  readonly ownerId: number;
  readonly table: WebAssembly.Table;
}

const tableCatalogs = new WeakMap<WebAssembly.Instance, readonly CatalogedTable[]>();

/**
 * The tables an instance exports for the list of its changed pages, by owner.
 *
 * WHY cached: a load asks for them, and a fork again for every module.
 * Listing the exports each time made a desktop with about 20 libraries a
 * process produce 350 MB of garbage while it booted. An instance's exports
 * never change.
 *
 * WHY names and not `Object.entries`: that makes a pair for each of the
 * 420,000 exports of LLVM's libraries, in every thread.
 */
export function tableCatalog(instance: WebAssembly.Instance, label: string): readonly CatalogedTable[] {
  let tables = tableCatalogs.get(instance);
  if (tables === undefined) {
    tables = Array.from(catalog(instance, WPK_FORK_TABLE_CATALOG_EXPORT_PREFIX), ([ownerId, table]) => {
      if (!(table instanceof WebAssembly.Table) || !(ownerId > 0)) {
        throw new Error(`${label}: a module exports something else than its table ${ownerId}`);
      }
      return { ownerId, table };
    }).sort((left, right) => left.ownerId - right.ownerId);
    tableCatalogs.set(instance, tables);
  }
  return tables;
}

/**
 * Where an import comes from, unless the host makes it: then a child's host
 * makes its own, and there is no record. A record's contents are the kind (4
 * bytes), 4 bytes of 0 and the value (8 bytes).
 */
const enum From {
  /** The bits of a JavaScript number, or of a BigInt. */
  Number = 1,
  BigInt = 2,
  /** A reference, whose number is in the record of the imported global itself. */
  Reference = 3,
  /** Another module: its number and that of its global or table. */
  Module = 4,
}

interface Source {
  readonly import: ForkImport;
  readonly from: From;
  readonly value: bigint;
}

interface Loaded {
  readonly module: WebAssembly.Module;
  readonly instance: WebAssembly.Instance;
  /**
   * The numbers that it got for imported globals, by `nameKey`.
   *
   * WHY only these: a module exports each global and table that it imports, as
   * the same object, so a fork finds the others there. LLVM's libraries import
   * 36,000 globals, and a list of them took tens of megabytes in every thread.
   */
  readonly numbers: ReadonlyMap<string, number | bigint>;
  /** Worked out at the first fork: most programs never do. */
  sources?: readonly Source[];
}

/** What a child read of its parent's records. */
interface Saved {
  readonly references: Pick<ForkReferences, "materialize">;
  /** By `key`. */
  readonly sources: ReadonlyMap<string, { readonly from: From; readonly value: bigint }>;
  readonly globals: ReadonlyMap<string, DataView>;
}

export type ForkWasmImports = Readonly<Record<string, Readonly<Record<string, unknown>>>>;

export interface PreparedForkImports {
  readonly imports: ForkWasmImports;
  complete(instance: WebAssembly.Instance): void;
}

const key = (table: boolean, activationId: number, owner: number): string => `${table ? "t" : "g"}${activationId}:${owner}`;
const nameKey = (module: string, name: string): string => `${module}\0${name}`;

const REFERENCES: readonly number[] = [
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_FUNCREF, WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXTERNREF,
  WPK_FORK_MODULE_STATE_GLOBAL_TYPE_EXNREF, WPK_FORK_MODULE_STATE_GLOBAL_TYPE_ANYREF,
];

/** The modules of one thread, as far as their imported globals and tables go. */
export class ForkModuleImports {
  readonly #loaded = new Map<number, Loaded>();
  /** The module and number of each Global and Table that is a module's own. */
  #owners = new WeakMap<object, readonly [activationId: number, owner: number]>();
  #saved: Saved | null = null;
  /** The mutable globals that the module of a child imports which is being instantiated, by `nameKey`. */
  #reading: { readonly activationId: number; readonly globals: ReadonlyMap<string, readonly ForkImport[]> } | null = null;

  constructor(private readonly label: string) {}

  /** From now on modules get what their parent's had, by its records at `root`. */
  openSaved(core: Pick<ForkCore, "records">, root: number, references: Saved["references"]): void {
    const sources = new Map<string, { from: From; value: bigint }>();
    const globals = new Map<string, DataView>();
    for (const { kind, activationId, ownerId, payload } of core.records(root)) {
      const isTable = kind === WPK_FORK_MODULE_STATE_RECORD_KIND_IMPORTED_TABLE_BINDINGS;
      const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
      if (isTable || kind === WPK_FORK_MODULE_STATE_RECORD_KIND_IMPORTED_GLOBAL_BINDINGS) {
        sources.set(key(isTable, activationId, ownerId), { from: view.getUint32(0, true), value: view.getBigUint64(8, true) });
      } else if (kind === WPK_FORK_MODULE_STATE_RECORD_KIND_MUTABLE_GLOBAL) {
        globals.set(key(false, activationId, ownerId), view);
      }
    }
    this.#saved = { references, sources, globals };
  }

  /** Every module exists. The records may go. */
  closeSaved(): void {
    this.#saved = null;
    this.#reading = null;
  }

  /** The imports to give a module, and what to do once it exists. */
  prepare(activationId: number, module: WebAssembly.Module, imports: ForkWasmImports): PreparedForkImports {
    if (this.#loaded.has(activationId)) throw new Error(`${this.label}: module ${activationId} exists already`);
    const given = this.#saved === null ? undefined : this.#given(activationId, module);
    const numbers = new Map<string, number | bigint>();
    const namespaces = new Map<string, object>();
    const namespace = (moduleName: string, from: object): object => new Proxy(from, {
      get: (target, name, receiver) => {
        if (typeof name !== "string") return Reflect.get(target, name, receiver);
        // A module can import one name several times. All of them are the same.
        const key = nameKey(moduleName, name);
        const value: unknown = given?.has(key) ? given.get(key) : Reflect.get(target, name, receiver);
        // No other import than a global is a number.
        if (typeof value === "number" || typeof value === "bigint") numbers.set(key, value);
        return value;
      },
    });
    return {
      imports: new Proxy(imports, {
        get: (target, name, receiver) => {
          const from: unknown = Reflect.get(target, name, receiver);
          if (typeof name !== "string" || typeof from !== "object" || from === null) return from;
          let wrapped = namespaces.get(name);
          if (wrapped === undefined) namespaces.set(name, wrapped = namespace(name, from));
          return wrapped;
        },
      }),
      complete: (instance) => {
        this.#reading = null;
        this.#loaded.set(activationId, { module, instance, numbers });
      },
    };
  }

  /** The imports of a child's module that its host does not make, by `nameKey`. */
  #given(activationId: number, module: WebAssembly.Module): ReadonlyMap<string, unknown> {
    const given = new Map<string, unknown>();
    const globals = new Map<string, ForkImport[]>();
    for (const entry of readForkImports(module)) {
      const name = nameKey(entry.module, entry.name);
      const source = this.#saved!.sources.get(key(entry.table, activationId, entry.owner));
      if (source !== undefined) {
        given.set(name, this.#find(activationId, entry, source.from, source.value));
      } else if (!entry.table && entry.mutable) {
        const same = globals.get(name);
        if (same === undefined) globals.set(name, [entry]);
        else same.push(entry);
      }
    }
    this.#reading = { activationId, globals };
    return given;
  }

  /** What a child gives a module for an import. */
  #find(activationId: number, entry: ForkImport, from: From, value: bigint): unknown {
    switch (from) {
      case From.Number:
        return new Float64Array(BigUint64Array.of(value).buffer)[0];
      case From.BigInt:
        return BigInt.asIntN(64, value);
      case From.Reference:
        return this.#saved!.references.materialize(
          this.#savedGlobal(activationId, entry).getUint32(WPK_FORK_MODULE_STATE_GLOBAL_HEADER_SIZE, true), entry.type);
      case From.Module: {
        const [source, owner] = [Number(value >> 32n), Number(value & 0xffff_ffffn)];
        const prefix = entry.table ? WPK_FORK_TABLE_CATALOG_EXPORT_PREFIX : WPK_FORK_GLOBAL_CATALOG_EXPORT_PREFIX;
        const found = this.#loaded.get(source)?.instance.exports[`${prefix}${owner}`];
        if (!(found instanceof (entry.table ? WebAssembly.Table : WebAssembly.Global))) {
          throw new Error(`${this.label}: module ${activationId} imports ${entry.module}.${entry.name} from module ${source}, `
            + "which does not have it or does not exist yet");
        }
        return found;
      }
      default:
        throw new Error(`${this.label}: a fork's records say nothing known of ${entry.module}.${entry.name}`);
    }
  }

  #savedGlobal(activationId: number, { module, name, owner, type }: ForkImport): DataView {
    const view = this.#saved!.globals.get(key(false, activationId, owner));
    if (view === undefined || view.byteLength < WPK_FORK_MODULE_STATE_GLOBAL_HEADER_SIZE + 4 || view.getUint8(0) !== type) {
      throw new Error(`${this.label}: a fork did not save global ${module}.${name} of module ${activationId}`);
    }
    return view;
  }

  /**
   * The value that a mutable integer global had in the parent, for a host that
   * makes the global again while the module's imports are read. Undefined if
   * the module does not import it, or this is not a child.
   */
  savedValue(moduleName: string, name: string): number | bigint | undefined {
    if (this.#saved === null || this.#reading === null) return undefined;
    const { activationId, globals } = this.#reading;
    let saved: number | bigint | undefined;
    for (const entry of globals.get(nameKey(moduleName, name)) ?? []) {
      const view = this.#savedGlobal(activationId, entry);
      const value = entry.type === WPK_FORK_MODULE_STATE_GLOBAL_TYPE_I64
        ? view.getBigUint64(WPK_FORK_MODULE_STATE_GLOBAL_HEADER_SIZE, true)
        : view.getUint32(WPK_FORK_MODULE_STATE_GLOBAL_HEADER_SIZE, true);
      if (saved !== undefined && saved !== value) {
        throw new Error(`${this.label}: imports of ${moduleName}.${name} have conflicting saved values`);
      }
      saved = value;
    }
    return saved;
  }

  remove(activationId: number): void {
    this.#loaded.delete(activationId);
  }

  /** Add the records for a child to a fork that is under way. */
  save(core: Pick<ForkCore, "appendRecord">): void {
    const lists = new Map<Loaded, readonly ForkImport[]>();
    for (const [activationId, loaded] of this.#loaded) {
      if (loaded.sources !== undefined) continue;
      const list = readForkImports(loaded.module);
      lists.set(loaded, list);
      // A module exports those that it imports, too.
      const imported = new Set(list.map(({ table, owner }) => key(table, 0, owner)));
      for (const [table, prefix] of [
        [false, WPK_FORK_GLOBAL_CATALOG_EXPORT_PREFIX], [true, WPK_FORK_TABLE_CATALOG_EXPORT_PREFIX],
      ] as const) {
        for (const [owner, value] of catalog(loaded.instance, prefix)) {
          if (!imported.has(key(table, 0, owner))) this.#owners.set(value as object, [activationId, owner]);
        }
      }
    }
    for (const [activationId, loaded] of this.#loaded) {
      loaded.sources ??= lists.get(loaded)!.flatMap((entry) => this.#sourceOf(activationId, loaded, entry));
      for (const { import: { table, owner }, from, value } of loaded.sources) {
        const payload = new Uint8Array(16);
        const view = new DataView(payload.buffer);
        view.setUint32(0, from, true);
        view.setBigUint64(8, value, true);
        core.appendRecord({
          kind: table
            ? WPK_FORK_MODULE_STATE_RECORD_KIND_IMPORTED_TABLE_BINDINGS
            : WPK_FORK_MODULE_STATE_RECORD_KIND_IMPORTED_GLOBAL_BINDINGS,
          activationId, ownerId: owner, payload,
        });
      }
    }
  }

  #sourceOf(activationId: number, { instance, numbers }: Loaded, entry: ForkImport): Source[] {
    const is = (from: From, bits: bigint): Source[] => [{ import: entry, from, value: BigInt.asUintN(64, bits) }];
    const prefix = entry.table ? WPK_FORK_TABLE_CATALOG_EXPORT_PREFIX : WPK_FORK_GLOBAL_CATALOG_EXPORT_PREFIX;
    const value = instance.exports[`${prefix}${entry.owner}`];
    if (!(value instanceof (entry.table ? WebAssembly.Table : WebAssembly.Global))) {
      throw new Error(`${this.label}: module ${activationId} does not export its import ${entry.module}.${entry.name}`);
    }
    const owner = this.#owners.get(value);
    if (owner !== undefined) return is(From.Module, BigInt(owner[0]) << 32n | BigInt(owner[1]));
    if (entry.mutable) return [];
    // The host gives no module a global of its own that holds a reference.
    if (REFERENCES.includes(entry.type)) return is(From.Reference, 0n);
    const number = numbers.get(nameKey(entry.module, entry.name));
    if (typeof number === "number") return is(From.Number, new BigUint64Array(Float64Array.of(number).buffer)[0]!);
    return number === undefined ? [] : is(From.BigInt, number);
  }

  clear(): void {
    this.closeSaved();
    this.#loaded.clear();
    this.#owners = new WeakMap();
  }
}
