
import { maybeDecompressImage } from "../../../host/src/vfs/vfs-image-transport";
import { ERRNO, OPEN_FLAGS } from "../../../host/src/generated/abi";
import type { FilesystemLayoutScope, VfsImageMetadata } from "./vfs-image-filesystem";
import type { ZipEntry } from "./zip";
import { sha256Words, snapshotPersistentImageReadBinding, type PersistentImageReadBinding } from "../../../host/src/vfs/image-integrity";
import { PositionedImageTargets, type PositionedImageTarget } from "./positioned-image-targets";
import { SAVED_COMPUTER_IMPORTS, SavedComputerFiles } from "./saved-computer-files";
import type { DiskDirectory } from "../../../host/src/vfs/disk-files";
import { ImageManifestMemoryScope, imageJsonOperationMemory } from "../../../host/src/vfs/image-manifest-memory";
import { storageMetadataError } from "../../../host/src/vfs/storage-memory-budget";
import {
  normalizeLazyArchiveMountPrefix,
  planLazyArchiveEntries,
} from "./lazy-archive-paths";

/**
 * Builder-facing filesystem backed by the Rust image module.
 *
 * # Why this exists
 *
 * The VFS image builders write images through the Rust image writer, so that
 * the image FORMAT has one implementation (in Rust, shared with the kernel)
 * rather than a TypeScript copy that agrees with it only by inspection. The recipes — which
 * packages go in the LAMP image, how WordPress is preinstalled — are product
 * configuration and are not touched. This is the seam they sit on.
 *
 * # The default module imports nothing
 *
 * `WebAssembly.instantiate(bytes)` is called with NO import object, because
 * `crates/kandelo-image-module` has no import section at all — not even `env.memory`.
 * That is verified on every build of the module rather than assumed here, and
 * it is what makes this a bridge to a self-contained component rather than a
 * new host surface: a host implements nothing for it. The separate positioned
 * variant imports one read function for OPFS-backed composition.
 */

/** Metadata a builder reads back, as `lstat` returns it. */
export interface KandeloImageStat {
  mode: number;
  uid: number;
  gid: number;
  /** The file's REAL length, whether or not its bytes are in the image. */
  size: number;
  ino: number;
  nlink: number;
  /** True when the image describes these bytes but does not contain them. */
  deferred: boolean;
  /** The archive backing a deferred file, or 0 when it is fetched standalone. */
  archiveId: number;
}

interface PersistentWriterExports {
  sm_stage_kifs_v3(target: number, capacityBlocks: bigint, identity: number): bigint;
  sm_persistent_image_begin(target: number, lengthLo: number, lengthHi: number): number;
  sm_persistent_image_push(pointer: number, length: number): number;
  sm_persistent_image_finish(): number;
  sm_persistent_image_check_step(): number;
  sm_persistent_image_identity_word(index: number): bigint;
  sm_persistent_image_cancel(): number;
  sm_persistent_image_inspect(lengthLo: number, lengthHi: number, ...binding: number[]): bigint;
}

export interface PersistentImageWriteResult {
  readonly identitySha256: string;
  readonly payloadLength: number;
  readonly physicalLength: number;
}
export interface PersistentImageWriteOptions {
  readonly signal?: AbortSignal;
  readonly onProgress?: (progress: { phase: "write" | "verify"; bytes: number; total: number }) => void | Promise<void>;
}

function imageStep<Value>(value: Value | PromiseLike<Value>, signal?: AbortSignal): Promise<Value> {
  if (signal === undefined) return Promise.resolve(value);
  return new Promise<Value>((resolve, reject) => {
    let active = true;
    const finish = (failed: boolean, result: unknown): void => {
      if (!active) return;
      active = false;
      signal.removeEventListener("abort", abort);
      if (failed) reject(result);
      else resolve(result as Value);
    };
    const abort = (): void => finish(true, signal.reason ?? new DOMException("Image operation aborted", "AbortError"));
    signal.addEventListener("abort", abort, { once: true });
    Promise.resolve(value).then(result => finish(false, result), error => finish(true, error));
    if (signal.aborted) abort();
  });
}

interface ModuleExports extends Partial<PersistentWriterExports> {
  memory: WebAssembly.Memory;
  sm_alloc(len: number): number;
  sm_free(ptr: number, len: number): void;
  sm_check_image_positioned?: (lengthLo: number, lengthHi: number, ...sha256Words: number[]) => number;
  sm_saved_computer_check?: (...imageSha256: number[]) => number;
  sm_disk_name?: (request: number, name: number, length: number) => number;
  sm_disk_reply?: (request: number, answer: number) => number;
  sm_image_policy?: (operation: number, input: number, inputLength: number, output: number, outputCapacity: number) => number;
  sm_original_program_reference?: (program: number, length: number, originalLength: bigint, digest: number) => number;
  sm_reset(rootMode: number, uid: number, gid: number): number;
  sm_image_metadata(out: number, outLen: number): number;
  sm_loaded_image_capacity(): bigint;
  sm_mkdir(p: number, pl: number, mode: number, uid: number, gid: number): number;
  sm_mkdir_parents(p: number, pl: number, mode: number, uid: number, gid: number): number;
  sm_symlink(t: number, tl: number, l: number, ll: number, uid: number, gid: number): number;
  sm_chmod(p: number, pl: number, mode: number): number;
  sm_chown(p: number, pl: number, uid: number, gid: number, clearSetid: number): number;
  sm_unlink(p: number, pl: number): number;
  sm_link(old: number, oldLen: number, path: number, pathLen: number): number;
  sm_write_file(p: number, pl: number, mode: number, c: number, cl: number): number;
  sm_write_file_chunk(p: number, pl: number, offset: bigint, mode: number, truncate: number, c: number, cl: number): number;
  sm_export_image_cancel(): void;
  sm_load_image(ptr: number, len: number): number;
  sm_set_metadata_budget_bytes(limit: number): number;
  sm_set_io_budget_bytes(limit: number): number;
  sm_metadata_used_bytes(): number;
  sm_load_image_positioned?: (lengthLo: number, lengthHi: number) => number;
  sm_load_persistent_image?: (lengthLo: number, lengthHi: number, ...binding: number[]) => number;
  sm_export_container_length?: () => bigint;
  sm_lstat(p: number, pl: number, o: number, ol: number): number;
  sm_readlink(p: number, pl: number, o: number, ol: number): number;
  sm_read_file(p: number, pl: number, offset: bigint, o: number, ol: number): number;
  sm_read_dir(p: number, pl: number, o: number, ol: number): number;
  sm_register_lazy_file(
    p: number, pl: number, archiveId: number, s: number, sl: number,
    size: bigint, mode: number, uid: number, gid: number,
    archiveBytes: bigint,
    archivePayload: number, archivePayloadLen: number,
    archiveUri: number, archiveUriLen: number,
    archiveDigest: number,
    cohortId: number, cohortIdLen: number,
    cohortMember: number, cohortMemberLen: number,
    cohortExpectedCount: number,
  ): number;
  sm_set_image_options(
    capacityBytes: bigint, p: number, pl: number,
    normalizeTimestampsMs: bigint,
  ): number;
  sm_check_headroom(minBytes: bigint, minInodes: bigint, o: number, ol: number): number;
  sm_layout_violations(o: number, ol: number, generalPurpose: number): number;
  sm_lazy_entries(o: number, ol: number): number;
  sm_export_image(): bigint;
  sm_export_image_read(offset: bigint, o: number, ol: number): number;
  sm_export_container_read(offset: bigint, o: number, ol: number): number;
  sm_image_read(offset: bigint, o: number, ol: number): number;
}

/**
 * A 64-character hex SHA-256 as the 32 bytes the image format stores.
 *
 * The builders carry digests as hex because that is how registries and lock
 * files write them; the format stores a value, and a fixed-length one, so that
 * no reader ever has to decide what a short digest means. Converting at this
 * boundary means a malformed digest fails at the producer that wrote it — with
 * the string in the message — instead of arriving in the image as a
 * plausible-looking wrong answer nobody can trace back.
 */
function sha256HexToBytes(hex: string): Uint8Array {
  if (!/^[0-9a-fA-F]{64}$/.test(hex)) {
    throw new Error(
      `lazy archive digest must be 64 hex characters (SHA-256), got ${JSON.stringify(hex)}`,
    );
  }
  const out = new Uint8Array(32);
  for (let i = 0; i < 32; i += 1) {
    out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

/**
 * Errno number to name, derived from the GENERATED table.
 *
 * Not a hand-written map: ABI knowledge copied into TypeScript by hand beside
 * a generator drifts from it, and a stale errno name in an error message sends
 * the reader after the wrong failure.
 */
const ERRNO_NAMES: ReadonlyMap<number, string> = new Map(
  Object.entries(ERRNO).map(([name, value]) => [value as number, name]),
);

export class KandeloImageError extends Error {
  constructor(readonly errno: number, operation: string, path: string) {
    const name = ERRNO_NAMES.get(errno) ?? `errno ${errno}`;
    super(`${name}: ${operation} ${path}`);
    this.name = "KandeloImageError";
  }
}

/**
 * Resolve `.` and `..` in a path the caller assembled.
 *
 * The module takes CANONICAL paths, because the kernel's `rootfs` walk treats
 * every component as a name to look up — the syscall layer normalizes before
 * it gets there. A symlink target is not canonical: `../../shared/curl` is the
 * ordinary way an archive spells a sibling, and joining it onto the link's
 * directory produces a path with `..` still in it, which the module answers
 * ENOENT for. That is not the module being wrong; it is path arithmetic the
 * caller owes, and doing it here keeps it in one place rather than at every
 * call site that follows a link.
 */
function canonicalize(path: string): string {
  const out: string[] = [];
  for (const part of path.split("/")) {
    if (part === "" || part === ".") continue;
    if (part === "..") {
      out.pop();
      continue;
    }
    out.push(part);
  }
  return `/${out.join("/")}`;
}

export class KandeloImageFs {
  private exportOwner: object | null = null;
  private persistentWriteActive = false;

  getMemoryPages(): number {
    return this.exports.memory.buffer.byteLength / 65536;
  }

  private constructor(
    private readonly exports: ModuleExports,
    private readonly targets?: PositionedImageTargets,
    private readonly savedComputer?: SavedComputerFiles,
  ) {
    if (typeof exports.sm_loaded_image_capacity !== "function") {
      throw new Error("Kandelo image module lacks its loaded-capacity export; rebuild the image modules");
    }
    if (typeof exports.sm_write_file_chunk !== "function" || typeof exports.sm_export_image_cancel !== "function") {
      throw new Error("Kandelo image module lacks bounded I/O and export cancellation; rebuild the image modules");
    }
  }

  /**
   * Instantiate the module and create an empty image tree.
   *
   * Synchronous instantiation is deliberate: builders are synchronous
   * top-to-bottom scripts, and a promise here would make every recipe async
   * for no benefit. `WebAssembly.Module` from bytes is fine at build time;
   * the size limit that makes it a problem in a browser does not apply.
   */
  /**
   * Install the module bytes every later {@link create} will use.
   *
   * For a host that cannot read a file — the browser — called once during boot
   * with bytes it fetched. Node needs this never: it reads
   * `local-binaries/kandelo_image_module32.wasm` itself.
   *
   * Idempotent for the same bytes and REFUSES a different module once one is
   * installed. Swapping it mid-session would mean two trees in one process
   * built by different writers, which nothing downstream is equipped to detect
   * and which would show up as an unreadable image much later.
   */
  static installModuleBytes(bytes: Uint8Array): void {
    if (installedModuleBytes !== null) {
      const same = installedModuleBytes.byteLength === bytes.byteLength;
      if (!same) {
        throw new Error(
          "KandeloImageFs already has module bytes installed and they differ "
            + `(${installedModuleBytes.byteLength} bytes vs ${bytes.byteLength}). `
            + "Two trees in one session built by different writers is not a "
            + "state anything downstream can notice.",
        );
      }
      return;
    }
    installedModuleBytes = bytes;
  }

  static create(
    moduleBytes: Uint8Array = defaultModuleBytes(),
    rootMode = 0o755,
  ): KandeloImageFs {
    // No import object: the module has no import section.
    //
    // `moduleBytes.buffer` rather than the view: since TypeScript 5.7 a
    // `Uint8Array<ArrayBufferLike>` is not assignable to `BufferSource`, and
    // `WebAssembly.Module` wants the buffer. Caught the first time anything
    // type-checked this directory.
    const instance = new WebAssembly.Instance(
      new WebAssembly.Module(
        moduleBytes.buffer.slice(
          moduleBytes.byteOffset,
          moduleBytes.byteOffset + moduleBytes.byteLength,
        ) as ArrayBuffer,
      ),
    );
    const fs = new KandeloImageFs(instance.exports as unknown as ModuleExports);
    fs.check(fs.exports.sm_reset(rootMode, 0, 0), "reset", "/");
    return fs;
  }

  static createFromPositionedImage(
    moduleBytes: Uint8Array,
    imageLength: number,
    readAt: (offset: number, destination: Uint8Array) => number,
    persistentBinding?: PersistentImageReadBinding,
    sourceSha256?: string,
  ): KandeloImageFs {
    if (!Number.isSafeInteger(imageLength) || imageLength <= 0) {
      throw new Error("positioned VFS image length is invalid");
    }
    const binding = persistentBinding === undefined ? undefined : snapshotPersistentImageReadBinding(persistentBinding);
    if (sourceSha256 !== undefined && (binding !== undefined || !/^[0-9a-f]{64}$/.test(sourceSha256))) {
      throw new Error("Positioned source digest requires a raw image and a valid SHA-256 identity");
    }
    const fs = this.instantiatePositioned(moduleBytes, readAt);
    const lengthLo = imageLength >>> 0;
    const lengthHi = Math.floor(imageLength / 0x1_0000_0000);
    if (sourceSha256 !== undefined) {
      const intact = fs.check(fs.exports.sm_check_image_positioned?.(lengthLo, lengthHi, ...sha256Words(sourceSha256))
        ?? -ERRNO.ENOSYS, "verifyPositionedSource", "");
      if (intact !== 1) throw new KandeloImageError(ERRNO.EIO, "verifyPositionedSource", "");
    }
    const load: ((lengthLo: number, lengthHi: number, ...words: number[]) => number) | undefined =
      binding === undefined ? fs.exports.sm_load_image_positioned : fs.exports.sm_load_persistent_image;
    if (typeof load !== "function") throw new Error("positioned VFS image module lacks its load export");
    fs.check(binding === undefined ? load(lengthLo, lengthHi) : load(lengthLo, lengthHi,
      ...sha256Words(binding.identitySha256), binding.dataCachePages, binding.indexCachePages),
    "loadImagePositioned", "");
    fs.refreshLoadedImageState();
    return fs;
  }

  static createPositioned(moduleBytes: Uint8Array, rootMode = 0o755): KandeloImageFs {
    const fs = this.instantiatePositioned(moduleBytes, () => -ERRNO.ENOSYS);
    fs.check(fs.exports.sm_reset(rootMode, 0, 0), "reset", "/");
    return fs;
  }

  static inspectPersistentImage(
    moduleBytes: Uint8Array,
    physicalLength: number,
    readAt: (offset: number, destination: Uint8Array) => number,
    identitySha256: string,
  ): number {
    return this.inspectPersistentImageState(moduleBytes, physicalLength, readAt, identitySha256).payloadLength;
  }

  static inspectPersistentImageState(
    moduleBytes: Uint8Array,
    physicalLength: number,
    readAt: (offset: number, destination: Uint8Array) => number,
    identitySha256: string,
  ): { payloadLength: number; memoryPages: number } {
    const { filesystem, payloadLength } = this.openPersistentImageInspector(moduleBytes, physicalLength, readAt, identitySha256);
    return { payloadLength, memoryPages: filesystem.getMemoryPages() };
  }

  static openPersistentImageInspector(
    moduleBytes: Uint8Array, physicalLength: number,
    readAt: (offset: number, destination: Uint8Array) => number,
    identitySha256: string,
  ): { filesystem: KandeloImageFs; payloadLength: number } {
    if (!Number.isSafeInteger(physicalLength) || physicalLength <= 0) {
      throw new Error("Persistent image length is invalid");
    }
    const words = sha256Words(identitySha256);
    const filesystem = this.instantiatePositioned(moduleBytes, readAt);
    const inspect = filesystem.exports.sm_persistent_image_inspect;
    if (typeof inspect !== "function") throw new Error("Image module lacks its persistent header inspector; rebuild the positioned image module");
    const length = inspect(physicalLength >>> 0, Math.floor(physicalLength / 0x1_0000_0000), ...words);
    if (length === -BigInt(ERRNO.EOPNOTSUPP)) {
      // The SHA-256 page-checking policy was an opt-in experiment and is
      // retired; only CRC32C images can be opened.
      throw new KandeloImageError(ERRNO.EOPNOTSUPP, "inspectPersistentImage",
        "image uses the retired SHA-256 checking option");
    }
    if (length < 0n) throw new KandeloImageError(Number(-length), "inspectPersistentImage", "");
    const payloadLength = Number(length);
    if (!Number.isSafeInteger(payloadLength) || payloadLength <= 0 || payloadLength >= physicalLength) {
      throw new KandeloImageError(ERRNO.EOVERFLOW, "inspectPersistentImage", "");
    }
    return { filesystem, payloadLength };
  }

  exportContainerLength(): number {
    if (this.persistentWriteActive) throw new Error("Persistent image writer is busy");
    if (this.exportOwner !== null) throw new Error("Image export is busy");
    if (typeof this.exports.sm_export_container_length !== "function") throw new Error("Image module lacks its export geometry; rebuild the positioned image module");
    const owner = {};
    this.exportOwner = owner;
    try {
      const length = this.exports.sm_export_container_length();
      if (length < 0n) throw new KandeloImageError(Number(-length), "exportContainerLength", "");
      const value = Number(length);
      if (!Number.isSafeInteger(value) || value <= 0) throw new KandeloImageError(ERRNO.EOVERFLOW, "exportContainerLength", "");
      return value;
    } finally {
      if (this.exportOwner === owner) {
        this.exportOwner = null;
        this.exports.sm_export_image_cancel();
      }
    }
  }

  private static instantiatePositioned(
    moduleBytes: Uint8Array,
    readAt: (offset: number, destination: Uint8Array) => number,
  ): KandeloImageFs {
    const module = new WebAssembly.Module(
      moduleBytes.buffer.slice(
        moduleBytes.byteOffset,
        moduleBytes.byteOffset + moduleBytes.byteLength,
      ) as ArrayBuffer,
    );
    const imports = WebAssembly.Module.imports(module);
    const expected = ["host_image_read", "host_image_target_size", "host_image_target_read",
      "host_image_target_write", "host_image_target_truncate", "host_image_target_flush", ...SAVED_COMPUTER_IMPORTS].sort();
    if (
      imports.length !== expected.length ||
      imports.some(item => item.module !== "env" || item.kind !== "function") ||
      imports.map(item => item.name).sort().some((name, index) => name !== expected[index])
    ) {
      throw new Error("positioned VFS image module has an unexpected import contract");
    }
    let memory: WebAssembly.Memory | undefined;
    const targets = new PositionedImageTargets(() => memory);
    const savedComputer = new SavedComputerFiles(() => memory);
    const env = {
        ...targets.imports,
        ...savedComputer.imports,
        host_image_read: (offset: bigint, ptr: number, len: number): number => {
          if (
            memory === undefined ||
            !Number.isSafeInteger(ptr) || ptr < 0 ||
            !Number.isSafeInteger(len) || len < 0 ||
            ptr + len > memory.buffer.byteLength
          ) return -ERRNO.EFAULT;
          const position = Number(offset);
          if (!Number.isSafeInteger(position) || position < 0) return -ERRNO.EOVERFLOW;
          try {
            const count = readAt(position, new Uint8Array(memory.buffer, ptr, len));
            if (!Number.isInteger(count) || count > len || count < -4095) return -ERRNO.EIO;
            return count;
          } catch {
            return -ERRNO.EIO;
          }
        },
    };
    const instance = new WebAssembly.Instance(module, { env });
    const exports = instance.exports as unknown as ModuleExports;
    memory = exports.memory;
    return new KandeloImageFs(exports, targets, savedComputer);
  }

  /**
   * A view over the module's memory, taken FRESH on every access.
   *
   * `sm_alloc` can grow the module's linear memory, which detaches every
   * previously created `ArrayBuffer` view. Caching one is the classic wasm
   * bridge bug: it works until the first allocation that grows memory, then
   * reads zeroes or throws, depending on the engine's mood.
   */
  private get mem(): Uint8Array {
    return new Uint8Array(this.exports.memory.buffer);
  }

  /**
   * The buffer this tree's bytes actually live in, for a caller that must
   * REGISTER it rather than read it.
   *
   * There is exactly one such caller and it is the reason this is public:
   * WebKit does not reclaim a large buffer held on the main thread when it
   * merely goes out of scope, so a build-time image has to be handed to
   * `trackTransientImageBuffer` to be reclaimed on teardown (the root fix for
   * the Safari image-switch OOM). This hands over the module memory the tree
   * lives in, which is as large as the image for the same reason.
   *
   * NOT a way to read or write the tree. It is live module memory and it
   * MOVES: every allocation may grow it and invalidate any view taken of it,
   * which is why `mem` above is a getter and never a cached field. Take it,
   * register it, do not keep it.
   */
  get transientBuffer(): ArrayBufferLike {
    return this.exports.memory.buffer;
  }

  private check(rc: number, operation: string, path: string): number {
    if (rc < 0) throw new KandeloImageError(-rc, operation, path);
    return rc;
  }

  /** Copy bytes into the module and run `fn` with the pointer, always freeing. */
  private withBytes<T>(bytes: Uint8Array, fn: (ptr: number, len: number) => T): T {
    const ptr = this.exports.sm_alloc(bytes.byteLength);
    if (ptr === 0) throw new Error("kandelo-image-module: allocation failed");
    try {
      this.mem.set(bytes, ptr);
      return fn(ptr, bytes.byteLength);
    } finally {
      this.exports.sm_free(ptr, bytes.byteLength);
    }
  }

  private withPath<T>(path: string, fn: (ptr: number, len: number) => T): T {
    return this.withBytes(encoder.encode(path), fn);
  }

  hasOriginalProgramReference(program: Uint8Array): boolean {
    const inspect = this.exports.sm_original_program_reference;
    if (typeof inspect !== "function") throw new Error("Kandelo image module lacks its original-reference reader; rebuild the image modules");
    return this.withBytes(program, (pointer, length) =>
      this.check(inspect(pointer, length, 0n, 0), "inspect original-program reference", "") === 1);
  }

  checkOriginalProgramReference(program: Uint8Array, original: { size: number; sha256: string }): void {
    if (!Number.isSafeInteger(original.size) || original.size < 0) throw new Error("Invalid original-program length");
    const inspect = this.exports.sm_original_program_reference;
    if (typeof inspect !== "function") throw new Error("Kandelo image module lacks its original-reference reader; rebuild the image modules");
    this.withBytes(program, (pointer, length) => this.withBytes(sha256HexToBytes(original.sha256), (digest) =>
      this.check(inspect(pointer, length, BigInt(original.size), digest), "check original-program reference", "")));
  }

  /** Digest bytes in pieces, or decide on an image binding. */
  imagePolicyCall(operation: number, input: Uint8Array): Uint8Array | number {
    const outputCapacity = 144;
    const policy = this.exports.sm_image_policy;
    if (policy === undefined) throw new Error("Image module lacks its image policy; rebuild the image modules");
    return this.withBytes(input, (pointer, length) => {
      const output = this.exports.sm_alloc(outputCapacity);
      if (output === 0) throw new Error("kandelo-image-module: allocation failed");
      try {
        const count = policy(operation, pointer, length, output, outputCapacity);
        return count < 0 ? count : this.mem.slice(output, output + count);
      } finally { this.exports.sm_free(output, outputCapacity); }
    });
  }

  /** Check, without changing it, that a saved computer started from the image with this digest. */
  async checkSavedComputer(directory: Pick<DiskDirectory, "list" | "open">, imageSha256: string): Promise<void> {
    const { sm_saved_computer_check: check, sm_disk_name: named, sm_disk_reply: replied } = this.exports;
    const { savedComputer } = this;
    if (!check || !named || !replied || savedComputer === undefined) {
      throw new Error("Image module lacks its saved computer check; rebuild the positioned image module");
    }
    const status = await new Promise<number>((resolve) => {
      // 0 while the module waits for its next answer.
      const tell = (status: number) => { if (status !== 0) resolve(status); };
      savedComputer.attach(directory, {
        name: async (request, name) => this.withBytes(new TextEncoder().encode(name),
          (pointer, length) => named(request, pointer, length)),
        reply: async (request, answer) => { tell(replied(request, answer)); return 0; },
      });
      tell(check(...sha256Words(imageSha256)));
    }).finally(() => { savedComputer.detach(); });
    if (status === 1) return;
    // The page may fall back to an earlier image only when nothing was saved.
    if (status === 2) throw new KandeloImageError(ERRNO.EIO, "checkSavedComputer", "nothing here started from this image");
    if (status === 3) throw new Error("Cannot prove the latest writable journal generation");
    throw savedComputer.failure ?? new KandeloImageError(-status, "checkSavedComputer", "");
  }

  /** Discard the tree. The release half of release-before-create. */
  reset(rootMode = 0o755): void {
    // One call: creating the root is part of the same transition, and a
    // filesystem with no root fails every path operation, so the state between
    // the two old calls was never one anything wanted.
    this.check(this.exports.sm_reset(rootMode, 0, 0), "reset", "/");
    this.lastMetadata = null;
    this.archiveIdsNeedRefresh = false;
  }

  setMetadataBudgetBytes(limit: number): void {
    if (!Number.isSafeInteger(limit) || limit <= 0 || limit > 0xffff_ffff) {
      throw new RangeError("metadata budget must be a positive u32 byte count");
    }
    this.check(this.exports.sm_set_metadata_budget_bytes(limit), "setMetadataBudgetBytes", "/");
  }

  setIoBudgetBytes(limit: number): void {
    if (!Number.isSafeInteger(limit) || limit <= 0 || limit > 0xffff_ffff) {
      throw new RangeError("I/O budget must be a positive u32 byte count");
    }
    this.check(this.exports.sm_set_io_budget_bytes(limit), "setIoBudgetBytes", "/");
  }

  metadataUsedBytes(): number {
    return this.exports.sm_metadata_used_bytes() >>> 0;
  }

  mkdir(path: string, mode: number, uid = 0, gid = 0): void {
    this.withPath(path, (p, pl) =>
      this.check(this.exports.sm_mkdir(p, pl, mode, uid, gid), "mkdir", path));
  }

  /** Create missing parents. Returns how many were created. */
  ensureDirRecursive(path: string, mode = 0o755, uid = 0, gid = 0): number {
    return this.withPath(path, (p, pl) =>
      this.exports.sm_mkdir_parents(p, pl, mode, uid, gid));
  }

  symlink(target: string, linkPath: string, uid = 0, gid = 0): void {
    this.withPath(target, (t, tl) =>
      this.withPath(linkPath, (l, ll) =>
        this.check(this.exports.sm_symlink(t, tl, l, ll, uid, gid), "symlink", linkPath)));
  }

  /**
   * {@link symlink} under the name `RootfsOverlayWriter` asks for, so this
   * bridge satisfies that interface.
   *
   * Not a second implementation: ownership was never optional in the module
   * call, only defaulted here. The `WithOwner` name is historical — a former
   * filesystem's `symlink` could not carry a uid — and `mkdirWithOwner` sits
   * beside `mkdir` for the same reason. Providing the name rather than
   * renaming the interface keeps that a rename, not a behaviour change.
   */
  symlinkWithOwner(target: string, path: string, uid: number, gid: number): void {
    this.symlink(target, path, uid, gid);
  }

  chmod(path: string, mode: number): void {
    this.withPath(path, (p, pl) =>
      this.check(this.exports.sm_chmod(p, pl, mode), "chmod", path));
  }

  /**
   * `-1` leaves a field unchanged, as POSIX chown does.
   *
   * The explicit mapping to `0xffff_ffff` is BEHAVIOURALLY REDUNDANT and kept
   * on purpose. Passing `-1` to a wasm `u32` parameter already yields the same
   * bit pattern, because JavaScript coerces arguments with ToInt32 — so a
   * mutation removing this mapping survives every test, and provably would.
   *
   * It stays because the equivalence is a property of the calling convention
   * rather than of this code: a future signature change to `i32`, or a caller
   * passing a BigInt, breaks the coincidence silently. Writing the sentinel
   * makes the intent legible to a reader who should not have to know ToInt32
   * to understand what `-1` means here.
   *
   * Recorded as an accepted surviving mutant, alongside the two in
   * `crates/kandelo-image-module/src/lib.rs`, so it is an explained result rather than
   * an unexplained red that teaches people to ignore the gate.
   */
  chown(path: string, uid: number, gid: number, clearSetid = false): void {
    const u = uid < 0 ? 0xffff_ffff : uid;
    const g = gid < 0 ? 0xffff_ffff : gid;
    this.withPath(path, (p, pl) =>
      this.check(this.exports.sm_chown(p, pl, u, g, clearSetid ? 1 : 0), "chown", path));
  }

  /** Create an actual hard link; replacement builders must preserve aliases. */
  link(oldPath: string, newPath: string): void {
    if (typeof this.exports.sm_link !== "function") throw new Error("Image module lacks hard-link creation; rebuild it");
    this.withPath(oldPath, (old, oldLen) => this.withPath(newPath, (path, pathLen) =>
      this.check(this.exports.sm_link(old, oldLen, path, pathLen), "link", newPath)));
  }

  unlink(path: string): void {
    this.withPath(path, (p, pl) =>
      this.check(this.exports.sm_unlink(p, pl), "unlink", path));
  }

  writeFile(path: string, content: Uint8Array, mode = 0o644): void {
    this.withPath(path, (p, pl) =>
      this.withBytes(content, (c, cl) =>
        this.check(this.exports.sm_write_file(p, pl, mode, c, cl), "write", path)));
  }

  writeFileChunk(path: string, offset: number, content: Uint8Array, mode = 0o644, truncate = false): number {
    if (!Number.isSafeInteger(offset) || offset < 0 || content.byteLength > 64 * 1024) {
      throw new KandeloImageError(ERRNO.EINVAL, "writeFileChunk", path);
    }
    const written = this.withPath(path, (pointer, pathLength) => this.withBytes(content, (data, length) =>
      this.check(this.exports.sm_write_file_chunk(pointer, pathLength, BigInt(offset), mode,
        truncate ? 1 : 0, data, length), "writeFileChunk", path)));
    if (written !== content.byteLength) throw new KandeloImageError(ERRNO.EIO, "writeFileChunk", path);
    return written;
  }

  /**
   * Create a file owned by `uid`/`gid`, the way the image builders do.
   *
   * The mode is not re-applied after the chown. `sm_chown` performs the POSIX
   * set-user-ID/set-group-ID clearing only when asked to with an explicit
   * flag, and this bridge does not set it, so `0o4755` stays `0o4755` and a
   * second chmod would be dead code. (A filesystem whose chown cleared the
   * set-ID bits unconditionally would need that re-chmod.)
   */
  createFileWithOwner(
    path: string,
    mode: number,
    uid: number,
    gid: number,
    content: Uint8Array,
  ): void {
    this.writeFile(path, content, mode);
    this.chown(path, uid, gid);
  }

  /** The directory peer of {@link createFileWithOwner}. */
  mkdirWithOwner(path: string, mode: number, uid: number, gid: number): void {
    this.mkdir(path, mode, uid, gid);
  }

  lstat(path: string): KandeloImageStat {
    // `out_len === 0` is the module's one size-probe convention, shared with
    // `sm_read_dir` and `sm_check_headroom`. Queried rather than hardcoded, so
    // nothing here bakes in a record length the module could change.
    const size = this.exports.sm_lstat(0, 0, 0, 0);
    const out = this.exports.sm_alloc(size);
    if (out === 0) throw new Error("kandelo-image-module: allocation failed");
    try {
      this.withPath(path, (p, pl) =>
        this.check(this.exports.sm_lstat(p, pl, out, size), "lstat", path));
      const view = new DataView(this.exports.memory.buffer, out, size);
      const field = (index: number) => Number(view.getBigUint64(index * 8, true));
      return {
        ino: field(STAT_FIELD.INO),
        mode: field(STAT_FIELD.MODE),
        nlink: field(STAT_FIELD.NLINK),
        uid: field(STAT_FIELD.UID),
        gid: field(STAT_FIELD.GID),
        size: field(STAT_FIELD.SIZE),
        deferred: field(STAT_FIELD.DEFERRED) !== 0,
        archiveId: field(STAT_FIELD.ARCHIVE_ID),
      };
    } finally {
      this.exports.sm_free(out, size);
    }
  }

  readlink(path: string): string {
    const cap = 4096;
    const out = this.exports.sm_alloc(cap);
    if (out === 0) throw new Error("kandelo-image-module: allocation failed");
    try {
      const n = this.withPath(path, (p, pl) =>
        this.check(this.exports.sm_readlink(p, pl, out, cap), "readlink", path));
      return decoder.decode(this.mem.subarray(out, out + n));
    } finally {
      this.exports.sm_free(out, cap);
    }
  }

  readFile(path: string): Uint8Array {
    // `stat`, NOT `lstat`, and the difference was a silent truncation.
    //
    // `sm_read_file` follows a final symlink — it is the same resolution
    // `open` performs — while `lstat` answers about the LINK, whose size is
    // the length of its target string. Sizing the buffer with `lstat` and
    // filling it through a following read meant that reading a 4 KiB file
    // through a 17-byte symlink returned its first 17 bytes, with no error
    // anywhere. A builder that copied a file through an alias would have
    // written a truncated one into an image.
    const { size } = this.stat(path);
    if (!Number.isSafeInteger(size) || size < 0 || size > 0xffff_ffff) {
      throw new KandeloImageError(ERRNO.EOVERFLOW, "read", path);
    }
    if (size === 0) return new Uint8Array(0);
    const out = this.exports.sm_alloc(size);
    if (out === 0) throw new Error("kandelo-image-module: allocation failed");
    try {
      const n = this.withPath(path, (p, pl) =>
        this.check(this.exports.sm_read_file(p, pl, 0n, out, size), "read", path));
      return this.mem.slice(out, out + n);
    } finally {
      this.exports.sm_free(out, size);
    }
  }

  /**
   * Directory entry names for a path.
   *
   * Two calls: the module reports the bytes required, then fills them. Safe
   * here because nothing mutates the tree between them — a build is
   * single-threaded and this is not a general-purpose filesystem API.
   *
   * The builders do not call this directly; they use the POSIX-shaped
   * `opendir`/`readdir`/`closedir` below, which this backs.
   */
  readDirNames(path: string): string[] {
    const required = this.withPath(path, (p, pl) =>
      this.check(this.exports.sm_read_dir(p, pl, 0, 0), "readdir", path));
    if (required === 0) return [];
    const out = this.exports.sm_alloc(required);
    if (out === 0) throw new Error("kandelo-image-module: allocation failed");
    try {
      const n = this.withPath(path, (p, pl) =>
        this.check(this.exports.sm_read_dir(p, pl, out, required), "readdir", path));
      return lengthPrefixedStrings(this.mem.subarray(out, out + n));
    } finally {
      this.exports.sm_free(out, required);
    }
  }

  /**
   * Where this tree breaks the Kandelo filesystem layout
   * (docs/filesystem-layout.md), one message per violation.
   *
   * The rule is `layout_violations` in `crates/runtime-core/src/image_policy.rs`,
   * the same function the build tools run over finished images. It reads
   * names and metadata only, so deferred files are never fetched.
   */
  layoutViolations(scope: FilesystemLayoutScope = "product"): string[] {
    const inspect = this.exports.sm_layout_violations;
    if (typeof inspect !== "function" || inspect.length !== 3) {
      throw new Error("Image module lacks the scoped filesystem layout audit; rebuild the image module");
    }
    const generalPurpose = Number(scope === "general-purpose");
    const required = this.check(inspect(0, 0, generalPurpose), "layoutViolations", "/");
    if (required === 0) return [];
    const out = this.exports.sm_alloc(required);
    if (out === 0) throw new Error("kandelo-image-module: allocation failed");
    try {
      const n = this.check(inspect(out, required, generalPurpose), "layoutViolations", "/");
      return lengthPrefixedStrings(this.mem.subarray(out, out + n));
    } finally {
      this.exports.sm_free(out, required);
    }
  }

  // ---------------------------------------------------------------------
  // POSIX-shaped handle APIs.
  //
  // The builders and their helpers call open/read/close and
  // opendir/readdir/closedir, so the bridge presents exactly that: the seam
  // adapts to the recipes rather than the other way round.
  //
  // The handles live HERE, in TypeScript, over the module's path-addressed
  // entry points — no iterator or descriptor lifetime crosses the wasm
  // boundary, so a builder that throws mid-loop cannot leak one inside the
  // module. It is the same choice `sm_read_dir` made by returning a snapshot.
  // ---------------------------------------------------------------------

  private readonly openFiles = new Map<
    number,
    { path: string; offset: number; mode: number }
  >();
  private readonly openDirs = new Map<number, { names: string[]; index: number }>();
  private nextHandle = 1;

  /** Open for reading. `flags` and `mode` are accepted and ignored: the
   * builders only ever open to read back what they wrote, and silently
   * accepting a write flag while not honouring it would be worse than the
   * narrow surface. */
  /**
   * Open a path and get a handle.
   *
   * The flags were ignored here until the builder recipes needed `write`, and
   * ignoring them was not harmless: every recipe opens with
   * `O_WRONLY|O_CREAT|O_TRUNC`, so a second build writing over an existing file
   * would have SPLICED into the old bytes instead of replacing them. A shorter
   * new file would have kept the old file's tail, which is the kind of wrong
   * that produces a working image containing something nobody wrote.
   *
   * Handles are the bridge's own: a path plus a cursor. The module addresses
   * files by path, so there is no kernel fd to mirror and no state to leak if a
   * caller forgets to close one.
   */
  open(path: string, flags = 0, mode = 0o644): number {
    const create = (flags & OPEN_FLAGS.O_CREAT) !== 0;
    const truncate = (flags & OPEN_FLAGS.O_TRUNC) !== 0;
    // Followed, not `lstat`'d, because the write below follows: the mode that
    // matters is the one on the file the name RESOLVES to, and a dangling
    // symlink is a path that does not exist yet, which is also what POSIX
    // `open` without `O_CREAT` reports for one.
    let existing: number | null = null;
    try {
      existing = this.stat(path).mode & 0o7777;
    } catch (error) {
      if (!create) throw error; // ENOENT, before a handle is issued.
    }
    // POSIX spends `mode` only on creation: an existing file keeps the
    // permissions it has, through a truncation and through every write. The
    // module's `sm_write_file` is the host's "replace this whole file" verb
    // and SETS the mode it is given, so the effective mode has to be chosen
    // here or a rewrite silently relabels the file. It did: rewriting
    // `/etc/shadow` through a helper that opens with `0o644` turned a 0640
    // shadow file into a world-readable one, and the only symptom was a
    // configuration predicate quietly answering "not configured".
    const effective = existing ?? mode;
    if (existing === null || truncate) {
      this.writeFile(path, new Uint8Array(0), effective);
    }
    const handle = this.nextHandle++;
    this.openFiles.set(handle, { path, offset: 0, mode: effective });
    return handle;
  }

  /**
   * Follow symlinks and stat what they point at.
   *
   * The module answers `lstat` only, because the kernel's own `rootfs::lstat`
   * is what it wraps. Resolving here rather than adding a following variant to
   * the module keeps the resolution in one place: a builder that wants the link
   * itself already has `lstat`, and a module entry point that differed only by
   * a boolean would be a second spelling of the same question.
   */
  stat(path: string): KandeloImageStat {
    // POSIX requires a bounded chain; forty is far above any real tree and far
    // below anything that could hang a build on a symlink cycle.
    let current = path;
    for (let hop = 0; hop < 40; hop += 1) {
      const st = this.lstat(current);
      if ((st.mode & 0o170000) !== 0o120000) return st;
      const target = this.readlink(current);
      current = canonicalize(
        target.startsWith("/")
          ? target
          : `${current.slice(0, current.lastIndexOf("/") + 1)}${target}`,
      );
    }
    throw new KandeloImageError(ERRNO.ELOOP, "stat", path);
  }

  write(
    handle: number,
    buffer: Uint8Array,
    position: number | null,
    length = buffer.byteLength,
  ): number {
    const open = this.openFiles.get(handle);
    if (!open) throw new Error(`kandelo-image-module: bad file handle ${handle}`);
    const at = position ?? open.offset;
    if (!Number.isSafeInteger(length) || length < 0 || !Number.isSafeInteger(at) || at < 0) {
      throw new KandeloImageError(ERRNO.EINVAL, "write", open.path);
    }
    const incoming = buffer.subarray(0, Math.min(length, buffer.byteLength, 64 * 1024));
    if (!Number.isSafeInteger(at + incoming.byteLength)) {
      throw new KandeloImageError(ERRNO.EOVERFLOW, "write", open.path);
    }
    if (incoming.byteLength === 0) return 0;
    const mode = this.stat(open.path).mode & 0o7777;
    const written = this.withPath(open.path, (pointer, pathLength) => this.withBytes(incoming, (data, count) =>
      this.check(this.exports.sm_write_file_chunk(pointer, pathLength, BigInt(at), mode, 0, data, count), "write", open.path)));
    if (written > incoming.byteLength) throw new KandeloImageError(ERRNO.EIO, "write", open.path);
    if (written > 0 && (mode & 0o6000) !== 0) this.chmod(open.path, mode);
    if (position === null) open.offset = at + written;
    return written;
  }

  /**
   * Read into `buf`. `position` of `null` means "from the handle's cursor",
   * matching the callers in `vfs-image-helpers.ts`.
   */
  read(handle: number, buf: Uint8Array, position: number | null, length: number): number {
    const open = this.openFiles.get(handle);
    if (!open) throw new Error(`kandelo-image-module: bad file handle ${handle}`);
    const at = position ?? open.offset;
    if (!Number.isSafeInteger(length) || length < 0 || !Number.isSafeInteger(at) || at < 0) {
      throw new KandeloImageError(ERRNO.EINVAL, "read", open.path);
    }
    const want = Math.min(length, buf.byteLength, 64 * 1024);
    if (want === 0) return 0;

    const out = this.exports.sm_alloc(want);
    if (out === 0) throw new Error("kandelo-image-module: allocation failed");
    try {
      const n = this.check(
        this.exports.sm_read_file(
          ...this.pathArgs(open.path), BigInt(at), out, want,
        ) as number,
        "read",
        open.path,
      );
      buf.set(this.mem.subarray(out, out + n), 0);
      if (position === null) open.offset += n;
      return n;
    } finally {
      this.exports.sm_free(out, want);
    }
  }

  close(handle: number): void {
    if (!this.openFiles.delete(handle)) {
      throw new Error(`kandelo-image-module: bad file handle ${handle}`);
    }
  }

  opendir(path: string): number {
    const names = this.readDirNames(path);
    const handle = this.nextHandle++;
    this.openDirs.set(handle, { names, index: 0 });
    return handle;
  }

  /** One entry, or `null` at the end — the shape the helpers' loops expect. */
  readdir(handle: number): { name: string } | null {
    const dir = this.openDirs.get(handle);
    if (!dir) throw new Error(`kandelo-image-module: bad directory handle ${handle}`);
    if (dir.index >= dir.names.length) return null;
    return { name: dir.names[dir.index++] };
  }

  closedir(handle: number): void {
    if (!this.openDirs.delete(handle)) {
      throw new Error(`kandelo-image-module: bad directory handle ${handle}`);
    }
  }

  /**
   * Copy a path into module memory and return its (ptr, len).
   *
   * Callers must free it. Used where a path and another buffer are live at
   * once and the nested `withPath` shape would read badly.
   */
  private pathArgs(path: string): [number, number] {
    const bytes = encoder.encode(path);
    const ptr = this.exports.sm_alloc(bytes.byteLength);
    if (ptr === 0) throw new Error("kandelo-image-module: allocation failed");
    this.mem.set(bytes, ptr);
    return [ptr, bytes.byteLength];
  }

  /**
   * Register a file whose bytes live in a lazy archive.
   *
   * `archiveBytes` is the archive's TOTAL length, not the member's. Fetching
   * one member means fetching the archive, and the kernel bounds that read, so
   * a member cannot be registered without it. Declaring the same archive twice
   * with the same length is a no-op; a different length is an error.
   */
  /**
   * Register a file fetched STANDALONE: no archive behind it, and `url` is the
   * whole of what says where its bytes are.
   *
   * Builder recipes use this positional form for standalone lazy files.
   * The object form below
   * registers an ARCHIVE MEMBER, which is a different operation that wore this
   * same name until now.
   */
  registerLazyFile(
    path: string,
    url: string,
    size: number,
    mode = 0o755,
    digestHex?: string,
  ): number {
    // The positional contract creates missing parents (0755, root): recipes
    // register lazy files
    // into directories nothing else populates (ScummVM's
    // /usr/share/scummvm/*.zip GUI data, #1441), and they relied on it. The
    // archive-member path below does the same for its members.
    this.ensureDirRecursive(path);
    this.registerArchiveMember({
      path,
      archiveId: 0,
      sourcePath: "",
      size,
      mode,
      archiveBytes: 0,
      archiveDescriptor: encoder.encode(url),
      // The address, typed. The descriptor above still carries the same URL,
      // because existing readers of the descriptor expect it there and this
      // bridge is not the place to break them; the difference is that the
      // kernel reads THIS one, and acts on it.
      archiveUri: url,
      // And what the bytes must hash to, when the builder knows. Without it a
      // file fetched by URL has its length as the only check — sudo and
      // sudo-lite ship setuid-root this way, so bytes of
      // the same length from a substituting host, a poisoned cache or a network
      // position execute as root inside the guest. A digest here is what makes
      // the kernel refuse them.
      archiveDigest: digestHex === undefined ? undefined : sha256HexToBytes(digestHex),
    });
    return 0;
  }

  /**
   * Register a whole lazy archive: every member of a zip, mounted under a
   * prefix, backed by one archive the fetcher will pull on first touch.
   *
   * **Every member is planned before any is created.** `planLazyArchiveEntries`
   * is the shared host validator — shared rather than copied,
   * because it is what stops a member called `../../etc/passwd` from landing
   * wherever path resolution takes it — and running it over the whole archive
   * first means a member rejected halfway cannot leave a partial tree behind.
   * A half-registered archive would be worse than a refused one: the image
   * would build, and be missing exactly the files nobody checked for.
   *
   * Returns the archive id assigned, which the caller needs for nothing today
   * and is returned because a second archive must not silently reuse the first
   * one's id.
   */
  registerLazyArchive(args: {
    url: string;
    entries: ZipEntry[];
    mountPrefix: string;
    symlinkTargets?: Map<string, string>;
    uid?: number;
    gid?: number;
    directoryMode?: number;
    integrity: { sha256?: string; bytes: number };
  }): number {
    this.refreshArchiveIds();
    const planned = planLazyArchiveEntries(
      args.url,
      args.entries,
      args.mountPrefix,
      args.symlinkTargets,
    );
    const archiveId = ++this.lastArchiveId;
    // What is LEFT of the archive's fetch description once the kernel's own
    // fields come out of it.
    //
    // `url`, `sha256` and `bytes` used to be in here. The kernel acts on all
    // three now — it relays the address, checks the digest, and bounds the
    // fetch with the length — so they are typed arguments below, and this blob
    // is no longer where the truth about them lives. `bytes` was the clearest
    // case: it was ALREADY a parameter beside this, so the descriptor was a
    // second copy of a fact the call had stated once.
    //
    // `mountPrefix` stays, because the kernel genuinely never reads it and a
    // CONSUMER does: rebuilding the kernel's lazy manifest from an image needs
    // the prefix, and inferring one from member paths would be inventing data
    // and would be wrong for any archive whose members do not share one.
    // NORMALIZED, not as given. `planLazyArchiveEntries` above already
    // normalizes this same value to place the members, so storing the raw one
    // here made the call record two different spellings of one fact -- and the
    // legacy writer recorded the normalized spelling, so the two producers
    // disagreed for any prefix ending in `/`. Every shell lazy-archive spec
    // uses `/usr/`.
    //
    // Nothing reads it yet: `buildRootfsResolution` keys its transport policy
    // by ADDRESS and never looks at a prefix. That is exactly why it is worth
    // fixing now -- an unread disagreement between two producers is the state
    // the errno signs were in until something read them.
    const descriptor = encoder.encode(JSON.stringify({
      mountPrefix: normalizeLazyArchiveMountPrefix(args.mountPrefix),
    }));
    const archiveBytes = args.integrity.bytes;
    // Raw bytes, not the hex the builders carry: a digest is a value, and the
    // module is not in the business of parsing one. Decoding here also means a
    // malformed hex string fails at the producer that wrote it rather than
    // arriving as a plausible-looking wrong digest.
    const archiveDigest = args.integrity.sha256 === undefined
      ? undefined
      : sha256HexToBytes(args.integrity.sha256);

    // Directories first, so a member never arrives before its parent.
    //
    // `ensureDirRecursive` makes a path's PARENTS, not the path itself — it is
    // `mkdir -p` of the containing directory, which is what every other caller
    // wants and reads wrong here. So a directory ENTRY needs both: its parents,
    // then itself with its own mode.
    for (const { entry, vfsPath } of planned) {
      if (!entry.isDirectory) continue;
      this.ensureDirRecursive(vfsPath, args.directoryMode, args.uid, args.gid);
      try {
        this.mkdirWithOwner(vfsPath, args.directoryMode ?? (entry.mode & 0o7777), args.uid ?? 0, args.gid ?? 0);
      } catch (error) {
        // An archive may name a directory its own members already implied.
        if ((error as { errno?: number }).errno !== ERRNO.EEXIST) throw error;
      }
    }
    for (const { entry, vfsPath, archivePath } of planned) {
      if (entry.isDirectory) continue;
      // The file's own path: its parents are exactly the directories it needs.
      this.ensureDirRecursive(vfsPath, args.directoryMode, args.uid, args.gid);
      if (entry.isSymlink) {
        const target = args.symlinkTargets?.get(entry.fileName);
        if (target === undefined) {
          throw new Error(`lazy archive symlink target missing: ${entry.fileName}`);
        }
        this.symlink(target, vfsPath, args.uid ?? 0, args.gid ?? 0);
        continue;
      }
      this.registerArchiveMember({
        path: vfsPath,
        archiveId,
        sourcePath: archivePath,
        size: entry.uncompressedSize,
        mode: entry.mode & 0o7777,
        uid: args.uid,
        gid: args.gid,
        archiveBytes,
        archiveDescriptor: descriptor,
        archiveUri: args.url,
        archiveDigest,
      });
    }
    return archiveId;
  }

  /** Register one compressed file using the same verified transport as an archive. */
  registerLazyZstdFile(args: {
    path: string;
    url: string;
    size: number;
    mode: number;
    uid?: number;
    gid?: number;
    directoryMode?: number;
    integrity: { sha256: string; bytes: number };
  }): number {
    if (!args.url.endsWith(".zst")) {
      throw new Error("A standalone Zstandard asset must have a .zst address");
    }
    const archiveDigest = sha256HexToBytes(args.integrity.sha256);
    this.ensureDirRecursive(args.path, args.directoryMode, args.uid, args.gid);
    this.refreshArchiveIds();
    const archiveId = ++this.lastArchiveId;
    this.registerArchiveMember({
      path: args.path,
      archiveId,
      sourcePath: args.path.slice(1),
      size: args.size,
      mode: args.mode,
      uid: args.uid,
      gid: args.gid,
      archiveBytes: args.integrity.bytes,
      archiveUri: args.url,
      archiveDigest,
    });
    return archiveId;
  }

  /** Archive ids are assigned here; 0 means "no archive" to the module. */
  private lastArchiveId = 0;
  private archiveIdsNeedRefresh = false;

  private refreshArchiveIds(): void {
    if (!this.archiveIdsNeedRefresh) return;
    for (const archive of this.lazyEntries().archives) {
      if (archive.archiveId > this.lastArchiveId) this.lastArchiveId = archive.archiveId;
    }
    this.archiveIdsNeedRefresh = false;
  }

  registerArchiveMember(args: {
    path: string;
    archiveId: number;
    sourcePath: string;
    size: number;
    mode: number;
    uid?: number;
    gid?: number;
    /**
     * The archive's total length. Pass `0` with `archiveId: 0` for a file
     * fetched standalone — there is no archive to bound a read of.
     */
    archiveBytes: number;
    /**
     * The archive's own fetch description — URL, transport, integrity digest.
     * Carried opaquely and never parsed. Optional here because whether a
     * producer must supply one is a policy question this bridge does not
     * answer; an image whose archives carry none is a real state, and a
     * visible one.
     */
    /**
     * With an archive, this describes the ARCHIVE. Without one
     * (`archiveId: 0`), it describes this FILE — and is then the only thing
     * that says where its bytes are, which is where a digest for a
     * URL-backed setuid binary belongs.
     */
    archiveDescriptor?: Uint8Array;
    /**
     * The activation cohort this ARCHIVE belongs to, if any.
     *
     * A cohort activates atomically: either every archive in it is fetched or
     * none is. Declared here rather than through a call of its own because a
     * cohort member IS an archive, and this is where an archive is named --
     * the same reasoning that puts `archiveBytes` here.
     *
     * Declared, not computed. The cohort's digest covers every member, so it
     * cannot be known while the first member is being registered; the module
     * completes the seal when the image is exported. A builder that names the
     * cohort on every member of an archive is doing the ordinary thing, and
     * repeating the same membership is a no-op.
     *
     * `expectedCount` is how many ARCHIVES the cohort holds. It is declared
     * rather than counted because a count taken from the archives that were
     * registered cannot notice the one that was not.
     */
    cohort?: { id: string; member: string; expectedCount: number };
    /**
     * Where the bytes are, and what they must hash to.
     *
     * With an archive these describe the ARCHIVE: a member is addressed by its
     * archive, and the image format refuses a second address on a member.
     * Without one (`archiveId: 0`) they describe this FILE, and the URI is
     * then the only thing in the world that says where its bytes are.
     *
     * Unlike `archiveDescriptor` the kernel READS both: it relays the address
     * when it asks the host for bytes, and it refuses bytes that do not match
     * the digest. Omitting the digest is a real state — every image built
     * before the format carried one has none — and it means the kernel cannot
     * verify this archive, visibly rather than silently.
     */
    archiveUri?: string;
    archiveDigest?: Uint8Array;
  }): void {
    const descriptor = args.archiveDescriptor ?? new Uint8Array(0);
    const cohortId = args.cohort?.id ?? "";
    const cohortMember = args.cohort?.member ?? "";
    const archiveUri = args.archiveUri ?? "";
    const archiveDigest = args.archiveDigest ?? new Uint8Array(0);
    if (archiveDigest.byteLength !== 0 && archiveDigest.byteLength !== 32) {
      throw new Error(
        `lazy archive digest must be 32 bytes (SHA-256), got ${archiveDigest.byteLength}`,
      );
    }
    // Set-ID plus deferred plus no digest is refused HERE, in the producer,
    // where it is still a build that can be fixed.
    //
    // The kernel meets the same combination as a fact about an image it has
    // already been handed, possibly from a shared link, and answers it by
    // demoting the bits (`demote_unverifiable_setid`) rather than refusing the
    // image — because refusing would let one bad inode deny the whole boot,
    // and because dropping set-ID on a mount you cannot vouch for is what
    // `nosuid` does. Both answers are right for their layer, and they are not
    // in tension: the builder's job is that no such image is ever produced,
    // the kernel's is that one produced elsewhere cannot escalate.
    //
    // There is no legitimate case this refuses. A digest cannot be computed
    // only when the bytes are not known at build time — and bytes nobody can
    // pin are exactly the bytes that must not run as root. Length is not a
    // substitute: a substituting host, a poisoned cache or a network position
    // supplies a different file of the same length for free.
    const SET_ID_BITS = 0o6000;
    if ((args.mode & SET_ID_BITS) !== 0 && archiveDigest.byteLength === 0) {
      const which = (args.mode & 0o4000) !== 0
        ? ((args.mode & 0o2000) !== 0 ? "set-user-ID and set-group-ID" : "set-user-ID")
        : "set-group-ID";
      throw new Error(
        `${args.path} is registered ${which} with mode ${
          args.mode.toString(8)
        } and its bytes are deferred, but no digest was declared for them. `
          + "Deferred bytes arrive from somewhere this image cannot vouch for, "
          + "so bytes of the right length would execute with elevated privilege. "
          + "Declare the SHA-256 of the bytes that will be served, or register "
          + "the file resident, or drop the set-ID bits.",
      );
    }
    this.withPath(args.path, (p, pl) =>
      this.withPath(args.sourcePath, (s, sl) =>
        this.withBytes(descriptor, (d, dl) =>
          this.withPath(archiveUri, (u, ul) =>
            this.withBytes(archiveDigest, (g, gl) =>
              this.withPath(cohortId, (c, cl) =>
                this.withPath(cohortMember, (m, ml) =>
                  this.check(
                    this.exports.sm_register_lazy_file(
                      p, pl, args.archiveId, s, sl,
                      BigInt(args.size), args.mode, args.uid ?? 0, args.gid ?? 0,
                      BigInt(args.archiveBytes),
                      dl === 0 ? 0 : d, dl,
                      ul === 0 ? 0 : u, ul,
                      // A null pointer is "no digest declared". The length is
                      // not passed because it is fixed: a length argument would
                      // let a truncated hash read as a short-but-present one.
                      gl === 0 ? 0 : g,
                      cl === 0 ? 0 : c, cl,
                      ml === 0 ? 0 : m, ml,
                      args.cohort?.expectedCount ?? 0,
                    ),
                    "registerLazyFile",
                    args.path,
                  ))))))));
  }

  /**
   * Whether `path`'s bytes are in the image.
   *
   * Replaces the two questions builder recipes asked the TypeScript filesystem
   * — `isPathDeferred` and `getLazyEntry(...) !== null` — which are real
   * product assertions ("dinit must be resident before service boot", "the
   * login program must be eager") and were the only reason those recipes
   * needed the implementation rather than an interface.
   *
   * Read from the stat record rather than a call of its own: whether a file's
   * bytes are present is metadata about the file, and `size` there is already
   * its real length whether or not it is deferred.
   *
   * The fetch URL is deliberately absent. Nothing reads one through this path,
   * and it lives in the deferred payload the kernel carries without reading.
   */
  /**
   * Free space and free inodes in the image this tree would export, judged
   * against a profile.
   *
   * Returns the four numbers whether or not the profile is met, because a
   * caller that only learns "no" cannot say by how much — and the message a
   * build script wants to print is not one a `no_std` policy should own.
   *
   * The arithmetic lives in Rust: this is a VERDICT, not a `statfs`. Exposing
   * the primitive would have moved a syscall and left the multiplication, the
   * comparison and the judgement on this side.
   */
  checkHeadroom(minimumFreeBytes: number, minimumFreeInodes: number): {
    met: boolean;
    freeBytes: number;
    requiredBytes: number;
    freeInodes: number;
    requiredInodes: number;
  } {
    const { capacityBytes: _ignored, ...verdict } =
      this.exportImageFacts(minimumFreeBytes, minimumFreeInodes);
    return verdict;
  }

  /**
   * Everything the module can say about the image this tree would export: the
   * headroom verdict, the numbers behind it, and the growth ceiling.
   *
   * One crossing rather than one per assertion: the builders assert several
   * things about one artifact, and each extra entry point is more host-facing
   * surface for the module to keep.
   */
  private exportImageFacts(minimumFreeBytes = 0, minimumFreeInodes = 0): {
    met: boolean;
    freeBytes: number;
    requiredBytes: number;
    freeInodes: number;
    requiredInodes: number;
    capacityBytes: number;
  } {
    const size = this.exports.sm_check_headroom(0n, 0n, 0, 0);
    const ptr = this.exports.sm_alloc(size);
    if (ptr === 0) throw new Error("kandelo-image-module: allocation failed");
    try {
      const rc = this.exports.sm_check_headroom(
        BigInt(minimumFreeBytes), BigInt(minimumFreeInodes), ptr, size,
      );
      const view = new DataView(this.exports.memory.buffer, ptr, size);
      const at = (i: number) => Number(view.getBigUint64(i * 8, true));
      // A breach is a VERDICT, not a failure to compute: the numbers under it
      // are the reason, and throwing would discard them. Anything else is a
      // real error.
      if (rc !== 0 && rc !== -ERRNO.EDOM) {
        throw new KandeloImageError(-rc, "checkHeadroom", "");
      }
      return {
        met: rc === 0,
        freeBytes: at(0),
        requiredBytes: at(1),
        freeInodes: at(2),
        requiredInodes: at(3),
        capacityBytes: at(4),
      };
    } finally {
      this.exports.sm_free(ptr, size);
    }
  }

  /**
   * The growth ceiling the exported image will declare.
   *
   * Asked of the producer rather than parsed out of the finished bytes: the
   * ceiling lives in the image's superblock, and reading
   * it here would put format parsing back on this side over an artifact the
   * module just produced.
   */
  exportCapacityBytes(): number {
    // From the same record as the headroom verdict: the builders make several
    // assertions about one artifact, and each is a separate ABI crossing only
    // if the module is asked one question at a time.
    return this.exportImageFacts().capacityBytes;
  }

  loadedImageCapacityBytes(): number {
    const capacity = Number(this.exports.sm_loaded_image_capacity());
    if (!Number.isSafeInteger(capacity) || capacity <= 0) {
      throw new Error("Kandelo image module has no loaded image capacity");
    }
    return capacity;
  }

  /**
   * Are the bytes this path REFERS TO absent from the image?
   *
   * Follows symlinks, and answers `false` for a path that does not exist.
   * Both matter, and both were wrong when this used `lstat` and threw:
   *
   * * A symlink is never itself deferred, so `lstat` answered about the LINK
   *   and said "not deferred" for every alias of a lazy binary. The shell
   *   composer skips a binary that is already lazy, so it re-registered
   *   `/bin/coreutils` and failed on an undeclared dependency — a product
   *   build, not a test. The filesystem this replaces resolved the path, and
   *   this is the faithful port of it.
   * A path that does not exist answers `false`, matching the filesystem this
   * replaces. I first made it THROW, reasoning that a caller asking about a
   * path it got wrong should hear about the typo — and a real caller settled
   * it the other way: `residentDinitBinaryState` treats "missing" as one of
   * its own outcomes and distinguishes it with `stat` a few lines later, so a
   * throw here meant that branch could never be reached. The speculative typo
   * lost to the concrete caller.
   *
   * The honest reading agrees: a path that is not there is not a DEFERRED
   * file, and callers that care whether it exists ask that question directly.
   * Only `ENOENT` is absorbed, so a broken tree still surfaces.
   */
  isPathDeferred(path: string): boolean {
    try {
      return this.stat(path).deferred;
    } catch (error) {
      if ((error as { errno?: number }).errno === ERRNO.ENOENT) return false;
      throw error;
    }
  }

  /**
   * The per-inode lazy registration for a path, or null when there is none.
   *
   * Recipes ask `getLazyEntry(p) !== null` as one HALF of
   * "are these bytes here?" — it covers a URL-backed SINGLE lazy file, while
   * `isPathDeferred` covers an archive or tree backing — and the assertions
   * built on the pair are "dinit must be resident before service boot" and
   * "the login program must be eager". A half that always says "no
   * registration" turns those into the other half alone, which drops exactly
   * the URL-backed case — and a stub that answers plausibly is worse than one
   * that throws.
   *
   * A URL-backed single is `deferred` with no archive behind it — which is the
   * same distinction `sm_lstat` already reports, so this needs no new module
   * surface.
   */
  getLazyEntry(path: string): { size: number; deferred: true } | null {
    let st;
    try {
      // Resolved, for the reason `isPathDeferred` gives: an alias of a lazy
      // binary is a symlink, and `lstat` answers about the link.
      st = this.stat(path);
    } catch {
      return null; // No such path is not a lazy registration.
    }
    return st.deferred && st.archiveId === 0
      ? { size: st.size, deferred: true }
      : null;
  }

  /**
   * The finished image's bytes, under the name the builders already call.
   *
   * Async to match what a recipe is handed today, not because anything here
   * waits: `exportImage()` is synchronous, and a bridge that pretended
   * otherwise would be inventing a difference. The signature exists so
   * `VfsImageFilesystem` can describe both implementations without either
   * having to change shape at the call sites.
   *
   * `materializeAll` and `normalizeTimestampsMs` are accepted and ignored.
   * Neither has meaning here — nothing in this filesystem is unmaterialised in
   * the sense the TypeScript one means, and its timestamps are already the
   * ones the builder set. Accepting and ignoring them is honest where
   * rejecting them would break a caller that passes a default it does not
   * depend on; a caller that DEPENDS on either is asking for behaviour this
   * filesystem does not have, and that is a gap to close rather than fake.
   */
  async saveImage(options?: {
    materializeAll?: boolean;
    metadata?: unknown;
    normalizeTimestampsMs?: number;
  }): Promise<Uint8Array> {
    if (options?.metadata !== undefined) {
      this.setImageMetadata(options.metadata);
    }
    if (options?.normalizeTimestampsMs !== undefined) {
      this.setExportTimestamp(options.normalizeTimestampsMs);
    }
    if (options?.materializeAll) {
      // Accepting an option and ignoring it is worse than not offering it: the
      // caller believes the artifact is what it asked for. `materializeAll`
      // means "fetch every deferred file and write its bytes in", and this
      // module has no fetcher -- the transports are the host's. Saying so is
      // the truthful answer; silently exporting a tree still full of deferred
      // stubs, under a name that promised otherwise, is not.
      throw new Error(
        "kandelo-image-module: materializeAll is not supported — the module carries " +
          "deferred descriptions and does not fetch them",
      );
    }
    return this.exportImage();
  }

  /**
   * Stamp this millisecond on every inode the next export emits.
   *
   * A build that produces the same tree from the same inputs must produce the
   * same BYTES, or every downstream cache keys on the wall clock. Only the
   * detached artifact is normalised: the live tree keeps truthful timestamps
   * while it is being worked on.
   */
  setExportTimestamp(ms: number | null): void {
    const previous = this.normalizeTimestampsMs;
    this.normalizeTimestampsMs = ms;
    try { this.setImageMetadata(this.imageOptionsMetadata()); }
    catch (error) { this.normalizeTimestampsMs = previous; throw error; }
  }

  private normalizeTimestampsMs: number | null = null;

  /**
   * Metadata the exported image will declare: the builder's statements about
   * its own artifact (`version`, `kernelAbi`, `createdBy`).
   *
   * Passed as bytes and never parsed by the kernel. Pass `null` to clear.
   */
  /**
   * The capacity the exported image should declare — a FLOOR on its growth
   * ceiling, not a size.
   *
   * A product declares this (`expectedMaxByteLength`) and its publication gate
   * checks the artifact against it. Without it the export sizes to its own
   * tree, so the image meets no declared capacity and has no runtime growth
   * room at all.
   *
   * Held here and sent with the metadata because both are statements about the
   * artifact rather than operations on the tree, and one export carries both.
   */
  private requestedCapacityBytes = 0;

  setImageCapacity(bytes: number): void {
    const previous = this.requestedCapacityBytes;
    this.requestedCapacityBytes = bytes;
    try { this.setImageMetadata(this.imageOptionsMetadata()); }
    catch (error) { this.requestedCapacityBytes = previous; throw error; }
  }

  private lastMetadata: unknown | null = null;

  private imageOptionsMetadata(): unknown | null {
    if (this.lastMetadata === undefined) this.lastMetadata = this.getImageMetadata();
    return this.lastMetadata;
  }

  /**
   * The image metadata this filesystem carries, or null when it carries none.
   *
   * **Read from the module, never from `lastMetadata`.** After a load the
   * KERNEL holds what the image declared and this bridge sent nothing, so the
   * replay buffer would answer confidently and wrongly — which is precisely
   * the derived-build case every caller of this is guarding.
   */
  getImageMetadata(): VfsImageMetadata | null {
    const size = this.check(
      this.exports.sm_image_metadata(0, 0),
      "getImageMetadata",
      "",
    );
    if (size === 0) return null;
    const scope = new ImageManifestMemoryScope(imageJsonOperationMemory);
    try {
      scope.retain(size);
      const buf = this.exports.sm_alloc(size);
      if (buf === 0) throw storageMetadataError();
      try {
        const n = this.check(
          this.exports.sm_image_metadata(buf, size),
          "getImageMetadata",
          "",
        );
        return JSON.parse(decoder.decode(this.mem.subarray(buf, buf + n))) as VfsImageMetadata;
      } finally { this.exports.sm_free(buf, size); }
    } finally {
      scope.dispose();
    }
  }

  setImageMetadata(metadata: unknown | null): void {
    const scope = new ImageManifestMemoryScope(imageJsonOperationMemory);
    try {
      const bytes = metadata === null
        ? new Uint8Array(0)
        : encoder.encode(scope.encode(metadata));
      this.withBytes(bytes, (pointer, length) =>
        this.check(
          this.exports.sm_set_image_options(
            BigInt(this.requestedCapacityBytes),
            bytes.byteLength === 0 ? 0 : pointer,
            length,
            // Negative means "each inode keeps its own times". There is no such
            // instant, so the whole negative range is free to mean unset without
            // stealing a representable value.
            BigInt(this.normalizeTimestampsMs ?? -1),
          ),
          "setImageMetadata",
          "",
        ));
      this.lastMetadata = metadata;
    } finally { scope.dispose(); }
  }

  /**
   * Read the metadata an image declares, without keeping the image.
   *
   * A static form, for callers that hold image BYTES and want to know what they say about themselves — a
   * publication gate checking an artifact's ABI, for instance — rather than
   * callers building a tree.
   *
   * It loads the image to read it, because the loader is what knows the
   * layout. That is heavier than finding the metadata host-side, and
   * deliberately so: a second reader of the format in TypeScript would drift
   * from the kernel's.
   */
  static readImageMetadata(image: Uint8Array): VfsImageMetadata | null {
    // `loadImage` decompresses, so this reads a `.kandelo-disk` too.
    const fs = KandeloImageFs.create();
    fs.loadImage(image);
    return fs.getImageMetadata();
  }

  /** Read standalone transport sizes using the authoritative Rust loader.
   * Its Wasm memory is ordinary ArrayBuffer memory; this never allocates SABs.
   */
  static readImageLazyFileSources(
    image: Uint8Array,
    moduleBytes?: Uint8Array,
  ): Array<{ url: string; size: number }> {
    const fs = KandeloImageFs.create(moduleBytes);
    fs.loadImage(image);
    return fs.lazyEntries().files.filter((entry) => entry.archiveId === 0)
      .map((entry) => ({ url: entry.uri, size: entry.size }));
  }

  /**
   * The growth ceiling an image declares, without keeping the image.
   *
   * A CEILING and not an allocation: the image says how far it may grow, and a
   * loader restoring it costs the inode table its share rather than the
   * declared room. That is the whole reason a builder can ask this of a 256 MiB
   * base without paying 256 MiB to find out.
   */
  static readImageCapacity(image: Uint8Array): { maxByteLength: number } {
    const fs = KandeloImageFs.create();
    fs.loadImage(image);
    return { maxByteLength: fs.loadedImageCapacityBytes() };
  }

  /**
   * Load a VFS image as the base layer, replacing whatever tree is present.
   * Returns the number of entries the kernel inserted.
   *
   * This is what a DERIVED build starts from: the kernel mounts the image,
   * walks it, and adopts its deferred linkage, so files the recipe never
   * touches keep their real sizes and their lazy backing.
   *
   * **Ownership transfers on success and only on success.** The module keeps
   * the buffer — a loaded image hands out nodes that are promises the kernel
   * can come back for those bytes later, so freeing after the load would make
   * every base file unreadable. It is not copied because `lamp.vfs` is 249 MiB
   * and a copy would mean both resident at once in a 32-bit address space. On
   * failure the module has not adopted it and this frees it, which is why the
   * free lives in a `catch` rather than a `finally`.
   */
  loadImage(
    compressedOrPlain: Uint8Array,
    options: { maxDecompressedBytes?: number } = {},
  ): number {
    // Shipped images are `.kandelo-disk`. The module reads IMAGES, not archives, so
    // a compressed one reached it as `EINVAL` -- a truthful refusal of the
    // wrong question. Decompression is transport, and it happens here for the
    // same reason it happened inside the filesystem this bridge replaces:
    // callers should not have to know whether the bytes they were handed came
    // from a `.vfs` or a `.kandelo-disk`. The bound is the caller's, and the frame
    // walk that enforces it runs before a byte is decompressed.
    const image = maybeDecompressImage(
      compressedOrPlain,
      options.maxDecompressedBytes,
    );
    const ptr = this.exports.sm_alloc(image.byteLength);
    if (ptr === 0) throw new Error("kandelo-image-module: allocation failed");
    let entries: number;
    try {
      this.mem.set(image, ptr);
      entries = this.check(
        this.exports.sm_load_image(ptr, image.byteLength),
        "loadImage",
        "",
      );
    } catch (error) {
      this.exports.sm_free(ptr, image.byteLength);
      throw error;
    }
    this.refreshLoadedImageState();
    return entries;
  }

  private refreshLoadedImageState(): void {
    this.lastMetadata = undefined;
    this.requestedCapacityBytes = this.loadedImageCapacityBytes();
    this.archiveIdsNeedRefresh = true;
    this.refreshArchiveIds();
    this.lastMetadata = this.getImageMetadata();
  }

  /**
   * Every deferred file and declared archive in the tree.
   *
   * What a builder compares when it asserts that a step disturbed nothing. The
   * identity of a deferred file is its path, inode, real size and backing
   * archive; an archive's is its id, length and fetch description.
   *
   * The descriptor is returned as BYTES and not parsed here. It is the
   * fetcher's to read -- a transport, an activation mode, a seal -- and this
   * bridge carries it for the same reason the kernel does: whoever fetches
   * decides whether a resource may be fetched, and carrying the bytes
   * authorises nothing.
   *
   * The ADDRESS and the DIGEST come back typed beside it, because the kernel
   * acts on both and so they are not the fetcher's private business any more.
   * Returning them this way is what lets a caller stop parsing them out of the
   * descriptor -- which is a thing the format says nobody does, and which one
   * caller was doing anyway because there was no other way to reach them.
   */
  lazyEntries(): {
    files: {
      path: string;
      ino: bigint;
      size: number;
      archiveId: number;
      sourcePath: string;
      descriptor: Uint8Array;
      uri: string;
      digest: Uint8Array;
    }[];
    archives: {
      archiveId: number;
      bytes: number;
      descriptor: Uint8Array;
      uri: string;
      digest: Uint8Array;
    }[];
  } {
    const required = this.check(this.exports.sm_lazy_entries(0, 0), "lazyEntries", "");
    const ptr = this.exports.sm_alloc(Math.max(required, 1));
    if (ptr === 0) throw new Error("kandelo-image-module: allocation failed");
    try {
      this.check(this.exports.sm_lazy_entries(ptr, required), "lazyEntries", "");
      const bytes = this.mem.slice(ptr, ptr + required);
      const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
      let at = 0;
      const u32 = () => {
        const value = view.getUint32(at, true);
        at += 4;
        return value;
      };
      const u64 = () => {
        const value = view.getBigUint64(at, true);
        at += 8;
        return value;
      };
      const blob = () => {
        const len = u32();
        const value = bytes.subarray(at, at + len);
        at += len;
        return value;
      };
      const text = () => decoder.decode(blob());
      const fileCount = u32();
      const archiveCount = u32();
      const files = [];
      for (let i = 0; i < fileCount; i++) {
        files.push({
          path: text(),
          ino: u64(),
          size: Number(u64()),
          archiveId: u32(),
          sourcePath: text(),
          descriptor: blob(),
          // Field order is the module's, and an object literal evaluates in
          // source order, so these must stay where the writer put them.
          uri: text(),
          digest: blob(),
        });
      }
      const archives = [];
      for (let i = 0; i < archiveCount; i++) {
        archives.push({
          archiveId: u32(),
          bytes: Number(u64()),
          descriptor: blob(),
          uri: text(),
          digest: blob(),
        });
      }
      if (at !== required) {
        // Every byte the module wrote must be accounted for. Trailing bytes
        // mean this reader and that writer disagree about the record set, and
        // a reader that stops early would silently drop whatever came after.
        throw new Error(
          `kandelo-image-module: lazy entry record set has ${required - at} trailing bytes`,
        );
      }
      return { files, archives };
    } finally {
      this.exports.sm_free(ptr, Math.max(required, 1));
    }
  }

  /**
   * Read the LOADED image's bytes at `offset` into `dest`, returning the
   * number copied and `0` at or past the end.
   *
   * This is the window the in-kernel rootfs overlay reads base-file content
   * through for the life of a session. It is NOT
   * `exportImage`: that one writes a new image from the current tree, so using
   * it here would rebuild the whole image on every base-file read — and,
   * because an export seals cohorts, would make a read mutate the tree it is
   * reading.
   */
  imageRead(offset: bigint, dest: Uint8Array): number {
    const ptr = this.exports.sm_alloc(dest.length);
    if (ptr === 0) throw new Error("kandelo-image-module: allocation failed");
    try {
      const n = this.check(
        this.exports.sm_image_read(offset, ptr, dest.length),
        "imageRead",
        "",
      );
      if (n > 0) {
        // A fresh view: the module may have grown its memory since `sm_alloc`,
        // which detaches any view taken before it.
        dest.set(this.mem.subarray(ptr, ptr + n));
      }
      return n;
    } finally {
      this.exports.sm_free(ptr, dest.length);
    }
  }

  private persistentWriterExports(): PersistentWriterExports {
    for (const name of ["sm_persistent_image_begin", "sm_persistent_image_push", "sm_persistent_image_finish",
      "sm_persistent_image_check_step", "sm_persistent_image_identity_word", "sm_persistent_image_cancel"] as const) {
      if (typeof this.exports[name] !== "function") throw new Error("Image module lacks its persistent writer; rebuild the positioned image module");
    }
    return this.exports as ModuleExports & PersistentWriterExports;
  }

  /** Stage and verify a standalone KIFS v3 volume in an empty positioned target. */
  stageKifsV3To(target: PositionedImageTarget, capacityBlocks: number, identity: Uint8Array): number {
    if (this.persistentWriteActive || this.targets === undefined) {
      throw new Error("KIFS v3 staging requires an idle positioned image module");
    }
    const stage = this.exports.sm_stage_kifs_v3;
    if (typeof stage !== "function") throw new Error("Image module lacks its KIFS v3 writer");
    if (!Number.isSafeInteger(capacityBlocks) || capacityBlocks < 2 || identity.length !== 32) {
      throw new KandeloImageError(ERRNO.EINVAL, "stageKifsV3", "");
    }
    this.persistentWriteActive = true;
    let token: number | undefined;
    let pointer = 0;
    try {
      token = this.targets.attach(target);
      pointer = this.exports.sm_alloc(identity.length);
      if (pointer === 0) throw new KandeloImageError(ERRNO.ENOMEM, "stageKifsV3", "");
      this.mem.set(identity, pointer);
      const result = stage(token, BigInt(capacityBlocks), pointer);
      if (result < 0n) throw new KandeloImageError(Number(-result), "stageKifsV3", "");
      if (result > BigInt(Number.MAX_SAFE_INTEGER)) {
        throw new KandeloImageError(ERRNO.EOVERFLOW, "stageKifsV3", "");
      }
      return Number(result);
    } finally {
      if (pointer !== 0) this.exports.sm_free(pointer, identity.length);
      if (token !== undefined) this.targets.detach(token);
      this.persistentWriteActive = false;
    }
  }

  async writePersistentImageTo(
    target: PositionedImageTarget,
    payloadLength: number,
    chunks: Iterable<Uint8Array> | AsyncIterable<Uint8Array>,
    options: PersistentImageWriteOptions = {},
  ): Promise<PersistentImageWriteResult> {
    if (this.persistentWriteActive) throw new Error("Persistent image writer is busy");
    if (this.targets === undefined) throw new Error("Persistent image writing requires the positioned image module");
    if (!Number.isSafeInteger(payloadLength) || payloadLength <= 0) {
      throw new Error("Persistent image length is invalid");
    }
    const writer = this.persistentWriterExports();
    this.persistentWriteActive = true;
    let token: number | undefined;
    let pointer = 0;
    let cancelRequired = false;
    let primaryFailure: unknown;
    let failed = false;
    let iterator: Iterator<Uint8Array> | AsyncIterator<Uint8Array> | undefined;
    let sourceComplete = false;
    try {
      options.signal?.throwIfAborted();
      token = this.targets.attach(target);
      const begun = writer.sm_persistent_image_begin(token, payloadLength >>> 0,
        Math.floor(payloadLength / 0x1_0000_0000));
      cancelRequired = begun !== -ERRNO.EBUSY;
      this.check(begun, "beginPersistentImage", "");
      pointer = this.exports.sm_alloc(65536);
      if (pointer === 0) throw new KandeloImageError(ERRNO.ENOMEM, "persistentImageScratch", "");
      let accepted = 0;
      let steps = 0;
      const progress = async (phase: "write" | "verify", bytes: number): Promise<void> => {
        options.signal?.throwIfAborted();
        await imageStep(options.onProgress?.({ phase, bytes, total: payloadLength }), options.signal);
        if (++steps % 16 === 0) await imageStep(new Promise<void>(resolve => setTimeout(resolve, 0)), options.signal);
        options.signal?.throwIfAborted();
      };
      await progress("write", 0);
      options.signal?.throwIfAborted();
      iterator = Symbol.asyncIterator in chunks
        ? chunks[Symbol.asyncIterator]() : chunks[Symbol.iterator]();
      for (;;) {
        options.signal?.throwIfAborted();
        const next = await imageStep(iterator.next(), options.signal);
        options.signal?.throwIfAborted();
        if (next.done) { sourceComplete = true; break; }
        const chunk = next.value;
        options.signal?.throwIfAborted();
        if (!(chunk instanceof Uint8Array) || chunk.length > payloadLength - accepted) {
          throw new KandeloImageError(ERRNO.EINVAL, "persistentImageInput", "");
        }
        for (let offset = 0; offset < chunk.length; offset += 65536) {
          const count = Math.min(65536, chunk.length - offset);
          this.mem.set(chunk.subarray(offset, offset + count), pointer);
          options.signal?.throwIfAborted();
          this.check(writer.sm_persistent_image_push(pointer, count), "writePersistentImage", "");
          accepted += count;
          await progress("write", accepted);
          options.signal?.throwIfAborted();
        }
      }
      if (accepted !== payloadLength) throw new KandeloImageError(ERRNO.EINVAL, "incompletePersistentImage", "");
      this.check(writer.sm_persistent_image_finish(), "finishPersistentImage", "");
      let checked = 0;
      await progress("verify", 0);
      options.signal?.throwIfAborted();
      for (;;) {
        const count = this.check(writer.sm_persistent_image_check_step(), "verifyStoredPersistentImage", "");
        if (count === 0) break;
        checked += count;
        await progress("verify", checked);
        options.signal?.throwIfAborted();
      }
      if (checked !== payloadLength) throw new KandeloImageError(ERRNO.EIO, "incompletePersistentImageReadback", "");
      const word = (index: number): number => {
        const value = writer.sm_persistent_image_identity_word(index);
        if (value < 0n) throw new KandeloImageError(Number(-value), "persistentImageIdentity", "");
        if (value > 0xffff_ffffn) throw new KandeloImageError(ERRNO.EIO, "persistentImageIdentity", "");
        return Number(value);
      };
      let identitySha256 = "";
      for (let index = 0; index < 8; index++) {
        const value = word(index);
        for (let byte = 0; byte < 4; byte++) identitySha256 += ((value >>> (byte * 8)) & 255).toString(16).padStart(2, "0");
      }
      const actualPayload = word(8) + word(9) * 0x1_0000_0000;
      const physicalLength = word(10) + word(11) * 0x1_0000_0000;
      if (actualPayload !== payloadLength || !Number.isSafeInteger(physicalLength) || physicalLength <= payloadLength) {
        throw new KandeloImageError(ERRNO.EIO, "persistentImageGeometry", "");
      }
      options.signal?.throwIfAborted();
      return Object.freeze({ identitySha256, payloadLength, physicalLength });
    } catch (error) {
      primaryFailure = error;
      failed = true;
      throw error;
    } finally {
      let sourceCleanupFailure: { error: unknown } | undefined;
      if (iterator !== undefined && !sourceComplete) {
        try {
          const cleanup = iterator.return?.();
          if (cleanup !== undefined) void Promise.resolve(cleanup).catch(error => {
            console.warn("Persistent image input cleanup did not complete successfully", error);
          });
        } catch (error) { sourceCleanupFailure = { error }; }
      }
      if (pointer !== 0) this.exports.sm_free(pointer, 65536);
      try {
        if (cancelRequired) this.check(writer.sm_persistent_image_cancel(), "cancelPersistentImage", "");
        if (token !== undefined) this.targets.detach(token);
        this.persistentWriteActive = false;
      } catch (cleanupFailure) {
        if (failed) throw new AggregateError([primaryFailure, cleanupFailure], "Persistent image operation and cleanup failed");
        throw cleanupFailure;
      }
      if (sourceCleanupFailure !== undefined) {
        throw new AggregateError(failed ? [primaryFailure, sourceCleanupFailure.error] : [sourceCleanupFailure.error],
          "Persistent image input cleanup failed");
      }
    }
  }

  async exportPersistentImageTo(
    target: PositionedImageTarget,
    options: PersistentImageWriteOptions = {},
  ): Promise<PersistentImageWriteResult> {
    if (this.persistentWriteActive) throw new Error("Persistent image writer is busy");
    if (typeof this.exports.sm_export_container_length !== "function") throw new Error("Image module lacks its export geometry; rebuild the positioned image module");
    const owner = {};
    this.exportOwner = owner;
    try {
      const length = this.exports.sm_export_container_length();
      if (length < 0n) throw new KandeloImageError(Number(-length), "persistentExportLength", "");
      return await this.writePersistentImageTo(target, Number(length), this.ownedExportChunks(this.exports.sm_export_container_read, 65536, owner), options);
    } finally {
      if (this.exportOwner === owner) {
        this.exportOwner = null;
        this.exports.sm_export_image_cancel();
      }
    }
  }

  /** The tree as an image, in pieces. The first one writes the whole image. */
  *exportImageChunks(chunkBytes = 1 << 20): IterableIterator<Uint8Array> {
    this.writeImage();
    yield* this.exportChunks(this.exports.sm_export_image_read, chunkBytes);
  }

  /** Have the module write the image. Returns its length. */
  private writeImage(): number {
    // The image belongs to the last export that began, like a container read.
    this.exportOwner = null;
    const length = this.exports.sm_export_image();
    if (length < 0n) throw new KandeloImageError(Number(-length), "exportImage", "");
    return Number(length);
  }

  /**
   * The tree as an image in the format before KIFS v3. Only the base of a
   * saved computer's journal still has it.
   */
  exportContainerChunks(chunkBytes = 1 << 20): IterableIterator<Uint8Array> {
    return this.exportChunks(this.exports.sm_export_container_read, chunkBytes);
  }

  private *exportChunks(read: ExportRead, chunkBytes: number): IterableIterator<Uint8Array> {
    if (!Number.isSafeInteger(chunkBytes) || chunkBytes <= 0) {
      throw new Error("kandelo-image-module: invalid export chunk size");
    }
    const owner = {};
    this.exportOwner = owner;
    try {
      yield* this.ownedExportChunks(read, chunkBytes, owner);
    } finally {
      if (this.exportOwner === owner) {
        this.exportOwner = null;
        this.exports.sm_export_image_cancel();
      }
    }
  }

  private *ownedExportChunks(read: ExportRead, chunkBytes: number, owner: object): IterableIterator<Uint8Array> {
    if (!Number.isSafeInteger(chunkBytes) || chunkBytes <= 0) {
      throw new Error("kandelo-image-module: invalid export chunk size");
    }
    if (this.exportOwner !== owner) throw new Error("kandelo-image-module: image export was superseded");
    const ptr = this.exports.sm_alloc(chunkBytes);
    if (ptr === 0) throw new Error("kandelo-image-module: allocation failed");
    try {
      let offset = 0n;
      for (;;) {
        if (this.exportOwner !== owner) throw new Error("kandelo-image-module: image export was superseded");
        const n = this.check(
          read(offset, ptr, chunkBytes),
          "exportImage",
          "",
        );
        if (n === 0) break;
        // A fresh view per chunk: the module may have grown its memory while
        // building the image, which detaches any view taken before.
        yield this.mem.slice(ptr, ptr + n);
        offset += BigInt(n);
      }
    } finally {
      if (this.exportOwner === owner) {
        this.exportOwner = null;
        this.exports.sm_export_image_cancel();
      }
      this.exports.sm_free(ptr, chunkBytes);
    }
  }

  /** The tree as an image, ready to compress and publish. */
  exportImage(chunkBytes = 1 << 20): Uint8Array {
    // One output of the final size. An image can be hundreds of megabytes, and
    // the module holds a copy of it until this returns.
    const image = new Uint8Array(this.writeImage());
    let at = 0;
    for (const chunk of this.exportChunks(this.exports.sm_export_image_read, chunkBytes)) {
      image.set(chunk, at);
      at += chunk.byteLength;
    }
    if (at !== image.byteLength) throw new KandeloImageError(ERRNO.EIO, "exportImage", "");
    return image;
  }

  /** {@link exportContainerChunks} in one piece. */
  exportContainer(chunkBytes = 1 << 20): Uint8Array {
    const parts = [...this.exportContainerChunks(chunkBytes)];
    const container = new Uint8Array(parts.reduce((total, part) => total + part.byteLength, 0));
    let at = 0;
    for (const part of parts) {
      container.set(part, at);
      at += part.byteLength;
    }
    return container;
  }
}

type ExportRead = ModuleExports["sm_export_image_read"];

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** Decode the module's `u32` length-prefixed UTF-8 records. */
function lengthPrefixedStrings(bytes: Uint8Array): string[] {
  const records: string[] = [];
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  let at = 0;
  while (at + 4 <= bytes.byteLength) {
    const len = view.getUint32(at, true);
    at += 4;
    records.push(decoder.decode(bytes.subarray(at, at + len)));
    at += len;
  }
  return records;
}

/**
 * Field order of the module's stat record: eight little-endian `u64`s.
 *
 * The module documents this layout and answers its length when called with
 * `out_len === 0`, so nothing here hardcodes a byte count.
 *
 * **This is deliberately not the generated ABI stat layout.** The obvious move
 * is to decode `process_layout::stat`, the record the syscall wire uses — one
 * authority, no second spelling. It cannot work: `host/src/generated/abi.ts`
 * carries `STRUCT_SIZE_WASM_STAT = 88` and no field offsets for it, so this
 * file would have to hand-copy them, and hand-maintained ABI knowledge drifts
 * from its generator. Six fields in a fixed order is a contract two files can hold
 * correctly; 88 bytes of copied kernel layout is not. If the generator later
 * emits those offsets to TypeScript, switching is right.
 */
const STAT_FIELD = {
  INO: 0,
  MODE: 1,
  NLINK: 2,
  UID: 3,
  GID: 4,
  SIZE: 5,
  DEFERRED: 6,
  ARCHIVE_ID: 7,
} as const;

/**
 * The module bytes a Node caller gets when it passes none.
 *
 * Reached through `process.getBuiltinModule` rather than a top-level
 * `import ... from "node:fs"`, and that is not a style choice. This file is
 * imported INSIDE THE BROWSER — the demo specs load it in the page, and the
 * worker entries will — so a static Node-builtin import puts one in the
 * browser's module graph, which breaks the browser build;
 * `host/test/browser-worker-node-globals.test.ts` exists to catch it.
 *
 * `getBuiltinModule` is synchronous, needs no import, and takes a runtime
 * string a bundler cannot follow. A browser reaching here gets a clear
 * instruction instead of a missing-module crash three frames deeper.
 */
/**
 * Module bytes installed by a host that cannot read a file.
 *
 * The browser is that host. `create()` is synchronous — it instantiates a
 * `WebAssembly.Module` and returns a tree — while fetching an asset is not, so
 * a browser cannot supply the bytes at the call. It installs them ONCE at boot
 * instead, and every later `create()` is as synchronous as Node's.
 *
 * Deliberately not a "provider" callback: a callback would let the bytes
 * change between two trees in one session, and two trees built by different
 * modules is a difference nothing downstream is prepared to notice.
 */
let installedModuleBytes: Uint8Array | null = null;

function defaultModuleBytes(): Uint8Array {
  if (installedModuleBytes !== null) return installedModuleBytes;
  const runtime = (globalThis as {
    process?: { getBuiltinModule?: (id: string) => unknown };
  }).process;
  const nodeFs = runtime?.getBuiltinModule?.("node:" + "fs") as
    | { readFileSync(path: string): Uint8Array }
    | undefined;
  if (nodeFs === undefined) {
    throw new Error(
      "KandeloImageFs.create() has no module bytes. Outside Node it cannot read "
        + "kandelo_image_module32.wasm from disk, so the host must install them once at "
        + "boot with KandeloImageFs.installModuleBytes(bytes) — the browser does "
        + "this in apps/browser-demos/lib/kernel-owned-boot.ts — or pass them "
        + "per call: KandeloImageFs.create(moduleBytes).",
    );
  }
  // `import.meta.dirname` is Node-only (this branch runs only under Node, where
  // `getBuiltinModule` exists), so the browser's type library does not declare
  // it; the cast keeps this file type-checking in both projects.
  const here = (import.meta as ImportMeta & { dirname: string }).dirname;
  const root = `${here}/../../..`;
  return new Uint8Array(nodeFs.readFileSync(`${root}/local-binaries/kandelo_image_module32.wasm`));
}
