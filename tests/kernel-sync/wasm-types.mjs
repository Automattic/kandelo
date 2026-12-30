// Minimal import-signature reader so stubs return the right JS type
// (number for i32/f32/f64, BigInt for i64).
function leb(buf, pos) {
  let result = 0, shift = 0, b;
  do { b = buf[pos++]; result += (b & 0x7f) * 2 ** shift; shift += 7; } while (b & 0x80);
  return [result, pos];
}

export function importSignatures(bytes) {
  const buf = new Uint8Array(bytes);
  const types = [];
  const imports = [];
  let pos = 8;
  while (pos < buf.length) {
    const id = buf[pos++];
    let size; [size, pos] = leb(buf, pos);
    const end = pos + size;
    if (id === 1) {
      let count; [count, pos] = leb(buf, pos);
      for (let i = 0; i < count; i++) {
        const form = buf[pos++];
        if (form !== 0x60) throw new Error("unsupported type form " + form);
        let np; [np, pos] = leb(buf, pos);
        const params = [...buf.slice(pos, pos + np)]; pos += np;
        let nr; [nr, pos] = leb(buf, pos);
        const results = [...buf.slice(pos, pos + nr)]; pos += nr;
        types.push({ params, results });
      }
    } else if (id === 2) {
      let count; [count, pos] = leb(buf, pos);
      const dec = new TextDecoder();
      for (let i = 0; i < count; i++) {
        let len; [len, pos] = leb(buf, pos);
        const module = dec.decode(buf.slice(pos, pos + len)); pos += len;
        [len, pos] = leb(buf, pos);
        const name = dec.decode(buf.slice(pos, pos + len)); pos += len;
        const kind = buf[pos++];
        if (kind === 0) { let t; [t, pos] = leb(buf, pos); imports.push({ module, name, kind: "function", type: types[t] }); }
        else if (kind === 2) { const f = buf[pos++]; let initial, maximum; [initial, pos] = leb(buf, pos); if (f & 1) [maximum, pos] = leb(buf, pos); imports.push({ module, name, kind: "memory", initial, maximum }); }
        else if (kind === 3) { pos += 2; imports.push({ module, name, kind: "global" }); }
        else if (kind === 1) { pos++; let f; [f, pos] = leb(buf, pos); [, pos] = leb(buf, pos); if (f & 1) [, pos] = leb(buf, pos); imports.push({ module, name, kind: "table" }); }
        else throw new Error("import kind " + kind);
      }
      return imports;
    }
    pos = end;
  }
  return imports;
}

// Build an import object: `impls[name]` overrides; everything else is a stub
// that records the call and returns zero of the right type.
export function stubImports(sigs, memory, impls = {}, calls = new Map()) {
  const env = {};
  for (const imp of sigs) {
    if (imp.kind === "memory") { env[imp.name] = memory; continue; }
    if (imp.kind !== "function") continue;
    if (impls[imp.name]) { env[imp.name] = impls[imp.name]; continue; }
    const i64 = imp.type.results[0] === 0x7e;
    const name = imp.name;
    env[name] = () => { calls.set(name, (calls.get(name) ?? 0) + 1); return i64 ? 0n : 0; };
  }
  return { env };
}

// The kernel's copies to and from a program's memory: `guest.memory`, a
// Uint8Array that may be replaced by a larger one.
export function guestCopies(kmem, guest) {
  const copy = (at, size, act) => {
    if (Number(at) + size > guest.memory.length) return -14;
    act(new Uint8Array(kmem.buffer), Number(at));
    return 0;
  };
  return {
    host_proc_read_bytes: (_, at, to, size) =>
      copy(at, size, (kernel, from) => kernel.set(guest.memory.subarray(from, from + size), to >>> 0)),
    host_proc_write_bytes: (_, at, from, size) =>
      copy(at, size, (kernel, to) => guest.memory.set(kernel.subarray(from >>> 0, (from >>> 0) + size), to)),
  };
}

// Give kernel instance `k` (exports) its own thread descriptor for `pid`,
// owned by Worker `owner` (its kernel lock identity, 2 to 2^31 - 1), the way
// host/src/direct/direct-kernel-instance.ts does: borrow the kernel's boot
// area under its lock word, create the descriptor, move to it.
export function selfAttach(k, kmem, pid, owner = pid + 100) {
  const BOOT_TLS = 16, BOOT_STACK_TOP = 16 + 256 + 32 * 1024;
  const boot = Number(k.KANDELO_DIRECT_BOOT.value);
  const words = new Int32Array(kmem.buffer);
  for (let holder; (holder = Atomics.compareExchange(words, boot >>> 2, 0, owner)) !== 0;) {
    Atomics.wait(words, boot >>> 2, holder, 1);
  }
  let desc;
  try {
    k.__stack_pointer.value = boot + BOOT_STACK_TOP;
    if (k.__tls_size.value) k.__wasm_init_tls(boot + BOOT_TLS);
    desc = k.kernel_direct_self_attach(4096, k.__tls_size.value, k.__tls_align.value, pid, pid, owner);
    if (!desc) throw new Error(`self_attach refused pid ${pid}`);
    k.__stack_pointer.value = k.kernel_direct_thread_stack_top(desc);
    const tls = k.kernel_direct_thread_tls_block(desc);
    if (tls) k.__wasm_init_tls(tls);
  } finally {
    Atomics.store(words, boot >>> 2, 0);
    Atomics.notify(words, boot >>> 2);
  }
  if (k.kernel_direct_attach(desc) !== 0) throw new Error("attach");
}

// A shared memory sized as the kernel module's memory import declares.
export function kernelMemory(sigs) {
  const m = sigs.find((i) => i.kind === "memory");
  return new WebAssembly.Memory({ initial: m.initial, maximum: m.maximum ?? 16384, shared: true });
}

// An instance that never attaches and never takes the lock, as the Worker
// supervisor holds (host/src/direct/direct-lock-observer.ts): it runs the
// lock-observer exports on the kernel's observer stack.
export function lockObserver(kmod, sigs, kmem) {
  const k = new WebAssembly.Instance(kmod, stubImports(sigs, kmem)).exports;
  k.__stack_pointer.value = Number(k.KANDELO_DIRECT_OBSERVER_STACK.value) + 1024;
  return k;
}
