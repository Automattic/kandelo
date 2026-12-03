import "../../../../host/src/browser-kernel-worker-entry";
import { observeComputer } from "../../../../benchmarks/kifs-io-observer.mjs";

const computers = new Map<string, ReturnType<typeof observeComputer>>();
const generationFiles = new WeakMap<FileSystemFileHandle, string>();
const lookup = FileSystemDirectoryHandle.prototype.getFileHandle;
// 2026-11-30: The access handle only knows its own name. Remember its
// owning computer when the adapter opens a generation file.
FileSystemDirectoryHandle.prototype.getFileHandle = async function (...args: Parameters<typeof lookup>) {
  const file = await lookup.apply(this, args);
  const name = /^(shell-comparison-[\w-]+)\.volume\.redo\.d$/.exec(this.name)?.[1];
  if (name !== undefined) generationFiles.set(file, name);
  return file;
};
const open = FileSystemFileHandle.prototype.createSyncAccessHandle;
FileSystemFileHandle.prototype.createSyncAccessHandle = async function (...args: Parameters<typeof open>) {
  const handle = await open.apply(this, args);
  const name = generationFiles.get(this)
    ?? /^(shell-comparison-[\w-]+)(?:\.g[01])?\.(?:volume(?:-seal|-redo|\.redo)?|journal)$/.exec(this.name)?.[1];
  if (!name) return handle;
  const observer = computers.get(name) ?? observeComputer(name);
  computers.set(name, observer);
  // publishKifsGeneration clears the seal, stages and verifies synchronously,
  // then writes the seal. Only volume/journal operations enter the counters.
  if (this.name.endsWith(".volume-seal")) {
    const truncate = handle.truncate.bind(handle);
    handle.truncate = size => {
      truncate(size);
      if (size === 0) observer.beginPreparation();
    };
    const write = handle.write.bind(handle);
    handle.write = (...parameters: Parameters<typeof write>) => {
      observer.endPreparation();
      return write(...parameters);
    };
    const close = handle.close.bind(handle);
    handle.close = () => { observer.endPreparation(); close(); };
    return handle;
  }
  const volume = this.name.endsWith(".volume") || this.name.endsWith(".checkpoint");
  const io = volume ? observer.volume() : observer;
  const read = handle.read.bind(handle);
  handle.read = (...parameters: Parameters<typeof read>) => io.read(() => read(...parameters), parameters[1]?.at);
  const write = handle.write.bind(handle);
  handle.write = (...parameters: Parameters<typeof write>) => {
    const at = parameters[1]?.at;
    return io.write(() => write(...parameters), at);
  };
  const flush = handle.flush.bind(handle);
  handle.flush = () => io.flush(flush);
  return handle;
};
