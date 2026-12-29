/** Saved computers on real files: what programs write is there again, and nobody's disk is replaced. */
import { createHash } from "node:crypto";
import { spawn, spawnSync } from "node:child_process";
import {
  copyFileSync, existsSync, linkSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmdirSync, rmSync,
  symlinkSync, unlinkSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { Worker } from "node:worker_threads";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../src/binary-resolver";
import {
  ABI_SYSCALLS, CH_ARGS, CH_ARG_SIZE, CH_ARGS_COUNT, CH_ERRNO, CH_RETURN,
  CH_STATUS, CH_SYSCALL, CHANNEL_STATUS_COMPLETE, CHANNEL_STATUS_PENDING, ERRNO,
} from "../src/generated/abi";
import { CAPTURED_STDIO, createCentralizedKernelWorkerTestDouble } from "../src/kernel-worker";
import { NodeKernelHost } from "../src/node-kernel-host";
import { configureRootfsOverlayFromImage } from "../src/process-lifecycle";
import type { DiskDirectory, DiskStorage } from "../src/vfs/disk-files";
import { NodePlatformIO } from "../src/vfs/host-directories";
import { nodeDiskDirectory } from "../src/vfs/node-overlay-storage";
import { NoValidOverlayGenerationError, OlderComputerError } from "../src/vfs/saved-computer";
import { capacityProgram } from "./fixtures/kifs-v3-guest";
import { persistenceOverwriteProgramPath } from "./fixtures/persistence-overwrite-program";
import { layOutProgram } from "./support/test-process";

const guestProgram = "/bin/persistence-overwrite";
const crashWriterPath = join(import.meta.dirname, "fixtures/persistent-rootfs-crash-writer.ts");
const tsxLoaderPath = join(import.meta.dirname, "../node_modules/tsx/dist/loader.mjs");
const encoder = new TextEncoder();
const text = (bytes: Uint8Array | null) => bytes === null ? null : new TextDecoder().decode(bytes);
const largeWriteBytes = 2 * 1024 * 1024;

const kernelPath = resolveBinary("kernel.wasm");
const kernel = Uint8Array.from(readFileSync(kernelPath)).buffer;

let directory: string;
let path: string;
beforeEach(() => {
  directory = mkdtempSync(join(tmpdir(), "kandelo-saved-computer-"));
  path = join(directory, "computer");
});
afterEach(() => rmSync(directory, { recursive: true, force: true }));

function makeImage(state = "abcdefgh", largeFileBytes = 0, options: { capacity?: number; dense?: boolean } = {}): Uint8Array {
  const filesystem = KandeloImageFs.create();
  if (options.capacity !== undefined) filesystem.setImageCapacity(options.capacity);
  filesystem.mkdir("/bin", 0o755);
  filesystem.writeFile(guestProgram, new Uint8Array(readFileSync(persistenceOverwriteProgramPath)), 0o755);
  filesystem.writeFile("/state", encoder.encode(state), 0o644);
  if (largeFileBytes > 0) filesystem.writeFile("/large", new Uint8Array(largeFileBytes), 0o644);
  if (options.dense) filesystem.writeFile("/snapshot-dense-base", encoder.encode("original"), 0o644);
  return filesystem.exportImage();
}

type HostOptions = ConstructorParameters<typeof NodeKernelHost>[0];

/** Use a computer, and close it whatever happens. */
async function use<T>(options: HostOptions, run: (host: NodeKernelHost) => Promise<T>): Promise<T> {
  const host = new NodeKernelHost(options);
  try {
    await host.init(kernel);
    return await run(host);
  } finally { await host.destroy(); }
}

const computer = (image: Uint8Array, options: HostOptions = {}, at = path): HostOptions =>
  ({ rootfsImage: image, experimentalResizablePersistencePath: at, ...options });
const existing = { requireExistingRootfsPersistence: true };

async function guest(host: NodeKernelHost, ...modes: string[]): Promise<void> {
  for (const mode of modes) {
    const { exit } = await host.spawnFromVfs(guestProgram, ["persistence-overwrite", ...(mode === "" ? [] : [mode])]);
    expect(await exit, mode).toBe(0);
  }
}

const state = async (host: NodeKernelHost) => text(await host.readFileFromVfs("/state"));

/** The files of a computer, by the names that follow its path. */
function diskFiles(at = path): Map<string, Buffer> {
  const prefix = `${at.slice(directory.length + 1)}.`;
  return new Map(readdirSync(directory).filter(name => name.startsWith(prefix) && !name.endsWith(".lock"))
    .map(name => [name.slice(prefix.length), readFileSync(join(directory, name))]));
}

describe("a saved computer", () => {
  it("keeps sparse, linked, renamed and special files across restarts", async () => {
    const image = makeImage();
    for (const mode of [
      "resize", "verify-resize", "verify-zero", "rename-state", "verify-rename", "unlink-state", "verify-unlink",
      "create-file", "verify-created", "verify-created-shrunk", "verify-created-link", "create-symlink",
      "verify-symlink", "verify-symlink-moved", "create-tree", "verify-tree", "verify-tree-moved",
      "verify-tree-removed", "set-metadata", "verify-metadata", "replace-open", "verify-replacement", "create-fifo",
      "verify-fifo", "create-socket", "verify-socket",
    ]) {
      await use(computer(image, mode === "resize" ? {} : existing), async host => {
        await guest(host, mode);
        if (mode === "resize" || mode === "verify-resize" || mode === "verify-zero") {
          const tail = 8 * 1024 * 1024 * 1024 + 7;
          expect(await host.readFileRangeFromVfs("/state", tail - 2, 6)).toEqual(
            mode === "resize" ? Uint8Array.of(0, 0, 71, 82, 79, 87) : new Uint8Array(6));
          expect(await host.readFileRangeFromVfs("/state", tail + 4, 16)).toEqual(new Uint8Array(0));
          expect(await host.readFileRangeFromVfs("/missing", 0, 1)).toBeNull();
          await expect(host.readFileRangeFromVfs("/state", 0, 1024 * 1024 + 1)).rejects.toThrow(RangeError);
        }
      });
    }
  }, 120_000);

  it.each(["mmap-sync", "mmap-syncfs", "mmap-sync-all", "mmap-fsync", "mmap-fdatasync", "sync", "syncfs"])(
    "makes %s durable before shutdown", async mode => {
      const image = makeImage();
      const copy = join(directory, "copy");
      await use(computer(image), async host => {
        await guest(host, mode);
        for (const [name, bytes] of diskFiles()) writeFileSync(`${copy}.${name}`, bytes);
      });
      expect(await use(computer(image, existing, copy), state)).toBe(mode.startsWith("mmap-") ? "MScdefgh" : "XYcdefgh");
    });

  it("keeps an unsynced write at a clean shutdown", async () => {
    const image = makeImage();
    await use(computer(image), host => guest(host, "unsynced"));
    expect(await use(computer(image, existing), state)).toBe("XYcdefgh");
  });

  it.each([["synced", "XYcdefgh"], ["unsynced", "abcdefgh"]])(
    "opens after SIGKILL with what was %s", async (writeMode, expected) => {
      const image = makeImage();
      const imagePath = join(directory, "base.kandelo-disk");
      writeFileSync(imagePath, image);
      const child = spawn(process.execPath,
        ["--import", tsxLoaderPath, crashWriterPath, imagePath, path, kernelPath, writeMode],
        { cwd: join(import.meta.dirname, "../.."), stdio: ["ignore", "ignore", "pipe", "ipc"] });
      let diagnostics = "";
      child.stderr!.setEncoding("utf8").on("data", (chunk: string) => { diagnostics += chunk; });
      const exited = new Promise<unknown>(resolve => child.once("exit", (code, signal) => resolve([code, signal])));
      try {
        await new Promise<void>((resolve, reject) => {
          child.once("message", message => message === "guest-exited" ? resolve() : reject(new Error(String(message))));
          child.once("exit", code => reject(new Error(`crash writer exited early (${code}): ${diagnostics}`)));
          child.once("error", reject);
        });
        child.kill("SIGKILL");
        expect(await exited).toEqual([null, "SIGKILL"]);
        expect(await use(computer(image, existing), state)).toBe(expected);
      } finally { child.kill("SIGKILL"); }
    }, 90_000);

  it("has one writer, in this process and in others", async () => {
    const image = makeImage();
    const imagePath = join(directory, "base.kandelo-disk");
    writeFileSync(imagePath, image);
    await use(computer(image), async host => {
      await expect(use(computer(image), async () => {})).rejects.toThrow();
      const contender = spawnSync(process.execPath,
        ["--import", tsxLoaderPath, crashWriterPath, imagePath, path, kernelPath, "synced"],
        { cwd: join(import.meta.dirname, "../.."), encoding: "utf8", timeout: 30_000 });
      expect(contender.status, contender.stderr).toBe(1);
      expect(contender.stderr).toContain("database is locked");
      await guest(host, "");
    });
    expect(await use(computer(image, existing), state)).toBe("XYcdefgh");
  }, 90_000);

  it("refuses a lock that is a directory, a dangling link or another name of its disk", async () => {
    const image = makeImage();
    const lock = `${path}.lock`;
    const refused = async (options = {}) =>
      await expect(use(computer(image, options), async () => {})).rejects.toThrow(/legacy or invalid lock/);
    mkdirSync(lock);
    await refused();
    expect(lstatSync(lock).isDirectory()).toBe(true);
    rmdirSync(lock);

    symlinkSync(join(directory, "missing-target"), lock);
    await refused();
    expect(existsSync(join(directory, "missing-target"))).toBe(false);
    unlinkSync(lock);

    await use(computer(image), async () => {});
    unlinkSync(lock);
    const before = diskFiles();
    linkSync(`${path}.g0.volume`, lock);
    await refused(existing);
    expect(diskFiles()).toEqual(before);
    unlinkSync(lock);
    expect(await use(computer(image, existing), state)).toBe("abcdefgh");
  });

  it("refuses a disk that has a second name", async () => {
    const image = makeImage();
    await use(computer(image), async () => {});
    const alias = join(directory, "alias");
    linkSync(`${path}.g0.volume`, alias);
    await expect(use(computer(image, existing), async () => {})).rejects.toThrow(/multiple hard links/);
    unlinkSync(alias);
    expect(await use(computer(image, existing), state)).toBe("abcdefgh");
  });

  it("needs no image, and is not made again when its disk is gone", async () => {
    const image = makeImage();
    await use(computer(image), host => guest(host, ""));
    expect(await use(computer(makeImage("different"), existing), state)).toBe("XYcdefgh");
    rmSync(`${path}.g0.volume`);
    const left = [...diskFiles().keys()];
    await expect(use(computer(image, existing), async () => {})).rejects.toBeInstanceOf(NoValidOverlayGenerationError);
    expect([...diskFiles().keys()]).toEqual(left);
  });

  it.each([
    ["its first journal", { "": "journal" }],
    ["a later journal", { ".g0.journal": "journal", ".g0.index": "index", ".g0.seal": "seal" }],
  ])("from before KIFS v3 is refused with %s, and left alone", async (_name, files) => {
    for (const [suffix, contents] of Object.entries(files)) writeFileSync(`${path}${suffix}`, contents);
    for (const options of [{}, existing]) {
      await expect(use(computer(makeImage(), options), async () => {})).rejects.toBeInstanceOf(OlderComputerError);
      expect(readdirSync(directory).filter(name => !name.endsWith(".lock")).sort())
        .toEqual(Object.keys(files).map(suffix => `computer${suffix}`).sort());
      for (const [suffix, contents] of Object.entries(files)) expect(readFileSync(`${path}${suffix}`, "utf8")).toBe(contents);
    }
  });

  it("keeps a write that is larger than the write cache", async () => {
    const image = makeImage("abcdefgh", largeWriteBytes + 4096);
    await use(computer(image), host => guest(host, "large"));
    const expected = new Uint8Array(largeWriteBytes + 4096);
    for (let index = 0; index < largeWriteBytes; index++) expected[index + 13] = ((index / 4096) ^ index) & 0xff;
    await use(computer(image, existing), async host => {
      expect(Buffer.compare((await host.readFileFromVfs("/large"))!, expected)).toBe(0);
      expect(await host.readFileRangeFromVfs("/large", 100_000, 1024 * 1024))
        .toEqual(expected.subarray(100_000, 100_000 + 1024 * 1024));
    });
  }, 90_000);

  it("keeps thousands of separate block writes, timestamps, and no closed file that was unlinked", async () => {
    const image = makeImage("abcdefgh", 32 * 1024 * 1024, { capacity: 256 * 1024 * 1024 });
    await use(computer(image), host => guest(host, "many", "many-timestamps", "orphan-many"));
    await use(computer(image, existing), host => guest(host, "verify-many-timestamps", "verify-orphan-many"));
  }, 180_000);

  it("rolls its journal over and needs it to open", async () => {
    const image = makeImage();
    const program = Uint8Array.from(readFileSync(capacityProgram)).buffer;
    const run = async (action: string, options = {}) => {
      let output = "";
      const collect = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
      await use(computer(image, { ...options, onStdout: collect, onStderr: collect }), async host => {
        expect(await host.spawn(program, ["kifs-capacity", action, "/"], { uid: 0, gid: 0 }), output).toBe(0);
      });
      return output.match(/^journal rollover inode=\d+ links=2 bytes=\d+$/m)?.[0];
    };
    const saved = await run("sustain-journal");
    expect(saved).toMatch(/bytes=229376$/);
    expect(await run("verify-journal", existing)).toBe(saved);

    const journals = [...diskFiles().keys()].filter(name => name.endsWith(".volume-redo"));
    expect(journals).toHaveLength(1);
    const journal = `${path}.${journals[0]}`;
    const bytes = readFileSync(journal);
    rmSync(journal);
    await expect(run("verify-journal", existing)).rejects.toBeInstanceOf(NoValidOverlayGenerationError);
    expect(existsSync(journal)).toBe(false);
    writeFileSync(journal, bytes);
    expect(await run("verify-journal", existing)).toBe(saved);
  }, 120_000);

  it("checkpoints a full journal while a mapped output still holds dirty pages", async () => {
    // A linker's output buffer overflows the redo log at munmap. The unmap's
    // writeback must wait for the checkpoint, that checkpoint must not wait
    // for the writeback, and exec's fence must not find the volume wedged.
    const image = makeImage();
    for (const action of ["mapped-journal", "verify-mapped-journal"]) {
      let output = "";
      const diagnostics: string[] = [];
      const collect = (_pid: number, bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
      await use(computer(image, { ...(action === "mapped-journal" ? {} : existing),
        onHostDiagnostic: event => diagnostics.push(event.message), onStdout: collect, onStderr: collect,
      }), async host => {
        if (action === "mapped-journal") await host.writeFileToVfs("/kifs-capacity", Uint8Array.from(readFileSync(capacityProgram)), 0o755);
        const { exit } = await host.spawnFromVfs("/kifs-capacity", ["/kifs-capacity", action, "/"], { uid: 0, gid: 0 });
        expect(await exit, output).toBe(0);
        expect(output).toContain("mapped journal output verified");
        expect(diagnostics.filter(message => /compaction failed|writeback/i.test(message))).toEqual([]);
      });
    }
  }, 120_000);

  it("exports an image that boots without the computer", async () => {
    const image = makeImage("abcdefgh", 0, { dense: true });
    const snapshot = join(directory, "snapshot.kandelo-disk");
    const again = join(directory, "again.kandelo-disk");
    await use(computer(image), async host => {
      await host.writeFileToVfs("/state", encoder.encode("SNAP"));
      await host.writeFileToVfs("/created", encoder.encode("created"));
      await guest(host, "create-fifo", "create-socket", "snapshot-sparse", "snapshot-dense-reextend");
    });
    await use(computer(image, existing), async host => {
      expect(await state(host)).toBe("SNAP");
      const integrity = await host.exportRootfsImageToFile(snapshot);
      const bytes = readFileSync(snapshot);
      expect(integrity).toMatchObject({ length: bytes.length, imageSha256: createHash("sha256").update(bytes).digest("hex") });
      expect(bytes.length).toBeLessThan(64 * 1024 * 1024);
      expect(bytes.toString("latin1", 0, 4)).toBe("KIFS");
      expect(KandeloImageFs.readImageCapacity(new Uint8Array(bytes)).maxByteLength)
        .toBeGreaterThanOrEqual(KandeloImageFs.readImageCapacity(image).maxByteLength);
      await expect(host.exportRootfsImageToFile(snapshot)).rejects.toThrow();
      expect(readFileSync(snapshot).equals(bytes)).toBe(true);
    });
    await use({ rootfsImageFile: snapshot }, async host => {
      expect(await state(host)).toBe("SNAP");
      expect(text(await host.readFileFromVfs("/created"))).toBe("created");
      await guest(host, "verify-fifo", "verify-socket", "verify-snapshot-sparse", "verify-snapshot-dense-reextend");
    });
    await use({ rootfsImageFile: snapshot }, host => host.exportRootfsImageToFile(again));
    await use({ rootfsImageFile: again }, host =>
      guest(host, "verify-snapshot-sparse", "verify-snapshot-dense-reextend"));
  }, 90_000);

  it("exports a bootable image of the moment, while it is used", async () => {
    const disk = join(directory, "bootable.kandelo-disk");
    await use(computer(makeImage()), async host => {
      await host.writeFileToVfs("/captured", Uint8Array.of(7));
      const exported = await host.exportBootableImage(disk);
      expect(exported.length).toBe(readFileSync(disk).length);
      await host.writeFileToVfs("/captured", Uint8Array.of(8));
      await use({ rootfsImageFile: disk }, async copy => {
        expect(await copy.readFileFromVfs("/captured")).toEqual(Uint8Array.of(7));
        expect(await state(copy)).toBe("abcdefgh");
      });
    });
  });
});

describe("a program's writes on a disk that fails", () => {
  type Fault = "write" | "partial" | "flush" | null;
  const quota = () => Object.assign(new Error("quota exceeded"), { code: "ENOSPC" });

  function faultingDirectory(at: string): DiskDirectory & { fault: Fault } {
    const files = nodeDiskDirectory(at);
    const faulty: DiskDirectory & { fault: Fault } = {
      ...files,
      fault: null,
      async open(name, create) {
        const file = await files.open(name, create);
        return file && {
          len: () => file.len(),
          readExactAt: (offset, bytes) => file.readExactAt(offset, bytes),
          truncate: length => file.truncate(length),
          close: () => file.close(),
          writeAllAt(offset, bytes) {
            if (faulty.fault === "partial") file.writeAllAt(offset, bytes.subarray(0, 128));
            if (faulty.fault === "write" || faulty.fault === "partial") throw quota();
            file.writeAllAt(offset, bytes);
          },
          flush() {
            if (faulty.fault === "flush") throw quota();
            file.flush();
          },
        };
      },
    };
    return faulty;
  }

  /** A kernel with the disk open and one process, whose system calls the test makes. */
  async function machine(image: Uint8Array, disk: DiskDirectory, onStorage?: (left: DiskStorage) => void) {
    const worker = createCentralizedKernelWorkerTestDouble({
      config: { maxWorkers: 4, dataBufferSize: 65536, useSharedMemory: true }, io: new NodePlatformIO(),
    });
    configureRootfsOverlayFromImage(worker, {
      imageLength: image.length,
      imageRead: (offset, destination) => {
        const bytes = image.subarray(offset, offset + destination.length);
        destination.set(bytes);
        return bytes.length;
      },
      nosuid: false,
    });
    await worker.init(kernel.slice(0));
    await worker.openSavedComputer(disk, { report: () => {}, onStorage });
    const pid = worker.createProcess(CAPTURED_STDIO);
    const layout = layOutProgram(worker, pid);
    const memory = new WebAssembly.Memory({ initial: layout.initialPages, maximum: layout.maximumPages, shared: true });
    const [channel] = worker.testAuthority.replaceProcessRegistrationForLifecycleTest({
      pid, memory, channelOffsets: [layout.channelOffset], pointerWidth: 4,
    });
    return {
      worker,
      // Taken anew each time: mapping a file grows the memory.
      bytes: () => new Uint8Array(memory.buffer),
      call(syscall: number, ...args: number[]) {
        const view = new DataView(memory.buffer, channel!.channelOffset);
        view.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
        view.setUint32(CH_SYSCALL, syscall, true);
        for (let index = 0; index < CH_ARGS_COUNT; index++) {
          view.setBigInt64(CH_ARGS + index * CH_ARG_SIZE, BigInt(args[index] ?? 0), true);
        }
        worker.testAuthority.dispatchScratchBoundarySyscallForTest(channel!);
        expect(view.getUint32(CH_STATUS, true)).toBe(CHANNEL_STATUS_COMPLETE);
        return { value: Number(view.getBigInt64(CH_RETURN, true)), errno: view.getUint32(CH_ERRNO, true) };
      },
    };
  }

  /** The state on a copy of the disk, as a restart would find it. */
  async function afterRestart<T>(image: Uint8Array, read: (host: NodeKernelHost) => Promise<T>): Promise<T> {
    const copy = join(directory, "copy");
    for (const name of diskFiles().keys()) copyFileSync(`${path}.${name}`, `${copy}.${name}`);
    return use(computer(image, existing, copy), read);
  }

  it.each((["write", "partial", "flush"] as const).flatMap(fault =>
    ([["fsync", ABI_SYSCALLS.Fsync], ["fdatasync", ABI_SYSCALLS.Fdatasync]] as const).map(sync => [fault, ...sync] as const)))(
    "report a mapped page that a %s fault kept from %s, and keep it", async (fault, _name, sync) => {
      const image = makeImage();
      const disk = faultingDirectory(path);
      const { bytes, call } = await machine(image, disk);
      bytes().set(encoder.encode("/state\0"), 1024);
      const file = call(ABI_SYSCALLS.Open, 1024, 2);
      expect(file.errno).toBe(0);
      const mapped = call(ABI_SYSCALLS.Mmap, 0, 4096, 3, 1, file.value, 0);
      expect(mapped.errno).toBe(0);
      bytes().set(encoder.encode("XY"), mapped.value);

      disk.fault = fault;
      expect(call(sync, file.value)).toEqual({ value: -1, errno: ERRNO.ENOSPC });
      expect(call(ABI_SYSCALLS.Pread, file.value, 4096, 2, 0)).toEqual({ value: 2, errno: 0 });
      expect(text(bytes().slice(4096, 4098))).toBe("XY");
      disk.fault = null;
      expect(["abcdefgh", "XYcdefgh"]).toContain(await afterRestart(image, state));
    });

  it.each((["write", "partial", "flush"] as const).flatMap(fault =>
    (["rename", "link", "unlink", "truncate"] as const).map(operation => [operation, fault] as const)))(
    "leave a whole old or new state when %s meets a %s fault", async (operation, fault) => {
      const image = makeImage();
      const disk = faultingDirectory(path);
      const { bytes, call } = await machine(image, disk);
      bytes().set(encoder.encode("/state\0"), 1024);
      bytes().set(encoder.encode("/target\0"), 2048);
      bytes().set(encoder.encode("/\0"), 3072);
      const root = call(ABI_SYSCALLS.Open, 3072, 0);
      expect(root.errno).toBe(0);
      disk.fault = fault;
      const changed = operation === "truncate" ? call(ABI_SYSCALLS.Truncate, 1024, 3)
        : call({ rename: ABI_SYSCALLS.Rename, link: ABI_SYSCALLS.Link, unlink: ABI_SYSCALLS.Unlink }[operation], 1024, 2048);
      // The change may be kept in memory, but then no sync says that it is on the disk.
      const synced = changed.errno === 0 ? call(ABI_SYSCALLS.Fsync, root.value) : changed;
      expect(synced).toEqual({ value: -1, errno: ERRNO.ENOSPC });
      disk.fault = null;
      const [found, target] = await afterRestart(image, async host =>
        [await state(host), text(await host.readFileFromVfs("/target"))]);
      const old = ["abcdefgh", null];
      const renewed = { rename: [null, "abcdefgh"], link: ["abcdefgh", "abcdefgh"], unlink: [null, null], truncate: ["abc", null] }[operation];
      expect([old, renewed]).toContainEqual([found, target]);
    });

  it("report that storage is short, and that a write was refused", async () => {
    const disk = faultingDirectory(path);
    const heard: DiskStorage[] = [];
    let hear = () => {};
    disk.hasRoom = () => false;
    const { worker, bytes, call } = await machine(makeImage(), disk, left => { heard.push(left); hear(); });
    const next = () => new Promise<void>(resolve => { hear = resolve; });
    const low = next();
    worker.startRootfsWriteback();
    try {
      await low;
      expect(heard).toEqual(["low"]);
      disk.fault = "write";
      bytes().set(encoder.encode("/state\0"), 1024);
      const full = next();
      const file = call(ABI_SYSCALLS.Open, 1024, 2);
      expect(call(ABI_SYSCALLS.Pwrite, file.value, 1024, 6, 0).errno).toBe(0);
      expect(call(ABI_SYSCALLS.Fsync, file.value)).toEqual({ value: -1, errno: ERRNO.ENOSPC });
      await full;
      expect(heard).toEqual(["low", "full"]);
    } finally {
      worker.stopRootfsWriteback();
    }
  });

  it("say what the host's storage said when the disk cannot be read", async () => {
    const image = makeImage();
    await use(computer(image), async () => {});
    const failure = Object.assign(new Error("injected read failure"), { code: "EIO" });
    const files = nodeDiskDirectory(path);
    const refusal = await machine(image, { ...files, async open(name, create) {
      const file = await files.open(name, create);
      return file && Object.assign(Object.create(file), { readExactAt: () => { throw failure; }, len: () => file.len(), close: () => file.close() });
    } }).catch((error: unknown) => error);
    expect(refusal).toBeInstanceOf(Error);
    expect(refusal).not.toBeInstanceOf(NoValidOverlayGenerationError);
    expect((refusal as Error).cause).toBe(failure);
  });
});

describe("a small memory budget", () => {
  it.each([
    ["renames", 80 * 1024, "rename-metadata"],
    ["new and removed files", 65536, "inode-history"],
    ["idle FIFOs", 8 * 1024 * 1024, "many-fifos"],
  ])("is enough for many %s, and to open the disk again", async (_name, budget, mode) => {
    const filesystem = KandeloImageFs.create();
    filesystem.setImageCapacity(512 * 1024 * 1024);
    filesystem.mkdir("/bin", 0o755);
    filesystem.writeFile(guestProgram, new Uint8Array(readFileSync(persistenceOverwriteProgramPath)), 0o755);
    filesystem.writeFile("/state", encoder.encode("abcdefgh"), 0o644);
    if (mode === "rename-metadata") {
      for (let index = 0; index < 32; index++) {
        filesystem.writeFile(`/base-rename-${String(index).padStart(3, "0")}`, new Uint8Array(), 0o644);
      }
    }
    const image = filesystem.exportImage();
    const limits = { kernelMaxPages: 1024, rootfsMetadataBytes: budget };
    const snapshot = join(directory, "snapshot.kandelo-disk");
    await use(computer(image, limits), async host => {
      await guest(host, mode);
      expect(await state(host)).toBe("abcdefgh");
    });
    await use(computer(image, { ...limits, ...existing }), async host => {
      await guest(host, `verify-${mode}`);
      expect(await host.getKernelMemoryPages()).toBeLessThanOrEqual(1024);
    });
    await use(computer(image, { ...limits, ...existing }), host => host.exportRootfsImageToFile(snapshot));
    await use({ rootfsImageFile: snapshot, ...limits }, host => guest(host, `verify-${mode}`));
  }, 180_000);

  it("is enough for an image of any number of files", async () => {
    const filesystem = KandeloImageFs.create();
    for (let index = 0; index < 2000; index++) filesystem.writeFile(`/image-entry-${index}`, new Uint8Array([index]), 0o644);
    const byte = await use({ rootfsImage: filesystem.exportImage(), rootfsMetadataBytes: 4096 },
      host => host.readFileFromVfs("/image-entry-1999"));
    expect([...byte!]).toEqual([1999 % 256]);
  });

  it("is named when what an image says about itself needs more", async () => {
    const filesystem = KandeloImageFs.create();
    const diagnostics: string[] = [];
    const image = await filesystem.saveImage({ metadata: { version: 1, createdBy: "a".repeat(5000) } });
    const failure = await use({ rootfsImage: image, rootfsMetadataBytes: 4096,
      onHostDiagnostic: diagnostic => diagnostics.push(diagnostic.message) }, async () => null).catch((error: Error) => error);
    expect(failure?.message).toContain("kernel refused the `/` VFS image (errno 12)");
    expect(failure?.message).toContain("metadata budget");
    expect(failure?.message).not.toContain("must be rebuilt");
    expect(diagnostics.some(message => message.includes("fatal kernel instance failure"))).toBe(false);
  });
});

it("frees an export after its destination refuses a write and keeps the kernel usable", async () => {
  const fixtureUrl = pathToFileURL(join(import.meta.dirname, "fixtures/export-cancellation-worker.ts")).href;
  const tsxApiUrl = pathToFileURL(join(import.meta.dirname, "../node_modules/tsx/dist/esm/api/index.mjs")).href;
  const worker = new Worker(`import { register } from ${JSON.stringify(tsxApiUrl)}; register(); await import(${JSON.stringify(fixtureUrl)});`, {
    eval: true, workerData: { image: makeImage(), kernelWasm: kernel, destination: join(directory, "readonly-output") },
  });
  try {
    const result = await new Promise<Record<string, any>>((resolve, reject) => {
      worker.once("message", resolve);
      worker.once("error", reject);
      worker.once("exit", code => reject(new Error(`export-cancellation worker exited before reporting (${code})`)));
    });
    expect(result.unexpected).toBeUndefined();
    expect(result.code).toBe("EBADF");
    // An export also drops what the kernel remembers of the files.
    expect(result.afterFailure).toBeLessThanOrEqual(result.baseline);
    expect(result.afterSuccess).toBeLessThanOrEqual(result.beforeSuccess);
    expect(result.length).toBeGreaterThan(1024 * 1024);
    expect(result.visible).toBe("usable");
  } finally { await worker.terminate(); }
});
