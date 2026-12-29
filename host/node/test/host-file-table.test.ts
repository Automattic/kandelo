import { closeSync, fstatSync, mkdtempSync, openSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, expect, it } from "vitest";
import { HOST_FILES_OF_PROGRAMS, HOST_FILES_OF_WORKER, OPEN_FLAGS } from "../../src/generated/abi";
import { HostDirectories } from "../src/vfs/host-directories";
import { HostFileTable } from "../src/vfs/host-file-table";
import { NodeTimeProvider } from "../../src/vfs/time";

it("gives each opener its own range of handles, and a place once at a time", () => {
  const table = new HostFileTable();
  const ofProgram = table.add(20, 1, true)!;
  const ofWorker = table.add(21, 0, false)!;
  expect(ofProgram).toBeGreaterThanOrEqual(HOST_FILES_OF_PROGRAMS);
  expect(ofProgram).toBeLessThan(HOST_FILES_OF_WORKER);
  expect(ofWorker).toBeGreaterThanOrEqual(HOST_FILES_OF_WORKER);
  // Another Worker sees the same files.
  const other = new HostFileTable(table.memory);
  expect(other.get(ofProgram)).toEqual({ fd: 20, mount: 1 });
  expect(other.get(ofWorker)).toEqual({ fd: 21, mount: 0 });
  // The same place, asked for in the other range, is no file.
  expect(other.get(ofProgram - HOST_FILES_OF_PROGRAMS + HOST_FILES_OF_WORKER)).toBeUndefined();
  expect(other.close(ofProgram)).toBe(20);
  expect(table.get(ofProgram)).toBeUndefined();
  expect(table.close(ofProgram)).toBeUndefined();
  expect([...table.ofPrograms()]).toEqual([]);
});

it("refuses a file when it is full, and serves again after a close", () => {
  const table = new HostFileTable();
  const handles: number[] = [];
  for (let handle; (handle = table.add(3, 0, true)) !== undefined;) handles.push(handle);
  expect(new Set(handles).size).toBe(handles.length);
  table.close(handles[7]!);
  expect(table.add(4, 0, true)).toBe(handles[7]);
  expect([...table.ofPrograms()]).toHaveLength(handles.length);
  expect(table.get(handles[0]!)).toBeUndefined();
});

let root: string;
beforeEach(() => { root = mkdtempSync(join(tmpdir(), "kandelo-host-file-table-")); });
afterEach(() => { rmSync(root, { recursive: true, force: true }); });

it("lets the kernel Worker use and close a file that a program opened", () => {
  writeFileSync(join(root, "file"), "hello");
  const table = new HostFileTable();
  const closed: number[] = [];
  const io = new HostDirectories([{ mountPoint: "/mnt", hostPath: root }], new NodeTimeProvider(), {
    table, close: (handle) => { closed.push(handle); },
  });
  io.foreignMountRoots();
  const handle = table.add(openSync(join(root, "file"), "r"), 0, true)!;
  const bytes = new Uint8Array(8);
  expect(io.read(handle, bytes, 1, 8)).toBe(4);
  expect(io.fstat(handle).size).toBe(5);
  // The thread that Node lets close it does so.
  expect(io.close(handle)).toBe(0);
  expect(closed).toEqual([handle]);
  closeSync(table.close(handle)!);
  expect(() => io.fstat(handle)).toThrow();
});

it("offers programs the files that the kernel Worker opened", () => {
  writeFileSync(join(root, "file"), "hello");
  const table = new HostFileTable();
  const io = new HostDirectories([{ mountPoint: "/mnt", hostPath: root }], new NodeTimeProvider(), {
    table, close: () => { throw new Error("the kernel Worker closes its own files"); },
  });
  const handle = io.openat(io.foreignMountRoots()[0]!.handle, "file", OPEN_FLAGS.O_RDWR, 0);
  const { fd, mount } = table.get(handle)!;
  expect(mount).toBe(0);
  expect(fstatSync(fd).size).toBe(5);
  expect(io.close(handle)).toBe(0);
  expect(table.get(handle)).toBeUndefined();
  expect(() => fstatSync(fd)).toThrow();
});
