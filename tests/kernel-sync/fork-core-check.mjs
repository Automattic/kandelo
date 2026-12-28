// The kernel's side of fork (crates/kernel/src/wasm_api/fork_core.rs) on the
// real kernel: two threads copy their changed tables through one program's
// memory, which stands in for the program and its Workers.
// WHY JavaScript: it drives the compiled kernel the way the hosts do.
// Usage (in scripts/dev-shell.sh): node fork-core-check.mjs <kernel.wasm>
import { readFileSync } from "node:fs";
import { guestCopies, importSignatures, stubImports, kernelMemory, selfAttach } from "./wasm-types.mjs";

const PAGE = 65536;
const FAULT = -(1n << 63n);
const ENOMEM = 12n;
const [CANCEL, SAVE_TABLES, RESTORE_TABLES] = [0, 1, 2];
const [DONE, CALL, WRITE_IDENTITY, CHECK_IDENTITY, REFERENCES] = [0, 1, 2, 3, 4];
const [TABLE, TABLE_PAGE] = [4, 5];
const REPORT_BYTES = 40;

const bytes = readFileSync(process.argv[2]);
const kmod = new WebAssembly.Module(bytes);
const sigs = importSignatures(bytes);
const failures = [];
const expect = (ok, what) => { console.log(`${ok ? "ok  " : "FAIL"} ${what}`); if (!ok) failures.push(what); };

/** A program's memory, and the mappings a fork makes in it. */
class Guest {
  memory = new Uint8Array(4 * PAGE);
  mapped = new Map();
  budget = Infinity; // how many more mappings succeed
  map(size) {
    if (this.budget-- <= 0) return -ENOMEM;
    const at = this.memory.length;
    const grown = new Uint8Array(at + size);
    grown.set(this.memory);
    this.memory = grown;
    this.mapped.set(at, size);
    return BigInt(at);
  }
  unmap(at, size) {
    if (this.mapped.get(at) !== size) return -22;
    this.mapped.delete(at);
    return 0;
  }
}

/** One thread of the program: its kernel instance and its tables. */
class Thread {
  constructor(kmem, guest, pid, owner, width = 4) {
    const imports = {
      ...guestCopies(kmem, guest),
      host_proc_map: (size) => guest.map(Number(size)),
      host_proc_unmap: (at, size) => guest.unmap(Number(at), Number(size)),
    };
    const k = new WebAssembly.Instance(kmod, stubImports(sigs, kmem, imports)).exports;
    selfAttach(k, kmem, pid, owner);
    Object.assign(this, { k, kmem, guest, width, tables: new Map() });
    this.report = k.kernel_fork_core_open(width, BigInt(3 * PAGE), 0);
    if (this.report === 0) throw new Error("no fork state");
  }
  view() { return new DataView(this.kmem.buffer, this.report, REPORT_BYTES); }
  text() {
    const view = this.view();
    return new TextDecoder().decode(
      new Uint8Array(this.kmem.buffer, view.getUint32(12, true), view.getUint32(16, true)).slice());
  }
  check(result) {
    if (result === FAULT) throw new Error(this.text());
    if (result < 0n) throw Object.assign(new Error(`errno ${-result}`), { errno: -result });
    return result;
  }
  addModule(id) { this.check(this.k.kernel_fork_core_add_module(id, 40, 64n)); this.tables.set(id, new Map()); }
  store(id, page, value) {
    this.check(this.k.kernel_fork_core_mark_table(id, 1, BigInt(page), 1n));
    this.tables.get(id).set(page, value);
  }
  /** What a module's save and restore exports do with their table 1. */
  call(name, id) {
    const { k, guest } = this;
    const words = (at) => new DataView(guest.memory.buffer, Number(at));
    if (name.endsWith("save")) {
      const pages = Number(this.check(k.kernel_fork_core_changed_pages(id, 1)));
      const head = this.check(k.kernel_fork_core_reserve_record(TABLE, id, 1, 56n));
      words(head).setUint32(4, pages, true);
      this.check(k.kernel_fork_core_commit_record(head));
      for (let ordinal = 0; ordinal < pages; ordinal++) {
        const page = this.check(k.kernel_fork_core_changed_page(id, 1, ordinal));
        const at = this.check(k.kernel_fork_core_reserve_record(TABLE_PAGE, id, 1, 28n));
        words(at).setBigUint64(0, page, true);
        words(at).setUint32(24, this.tables.get(id).get(Number(page)) ?? 0, true);
        this.check(k.kernel_fork_core_commit_record(at));
      }
    } else {
      const pages = words(this.check(k.kernel_fork_core_find_record(TABLE, id, 1, 0))).getUint32(4, true);
      for (let ordinal = 0; ordinal < pages; ordinal++) {
        const at = this.check(k.kernel_fork_core_find_record(TABLE_PAGE, id, 1, ordinal));
        this.store(id, Number(words(at).getBigUint64(0, true)), words(at).getUint32(24, true));
      }
    }
  }
  run(operation, at = 0n) {
    this.check(this.k.kernel_fork_core_begin(operation, at));
    const references = [];
    for (let answer = 0; ;) {
      this.check(this.k.kernel_fork_core_step(answer));
      answer = 0;
      const view = this.view();
      const [kind, id, detail] = [0, 4, 8].map((offset) => view.getUint32(offset, true));
      const place = Number(view.getBigUint64(24, true));
      if (kind === DONE) return references;
      if (kind === CALL) {
        try { this.call(this.text(), id); } catch (error) {
          this.run(CANCEL);
          throw error;
        }
      }
      else if (kind === WRITE_IDENTITY) this.guest.memory.fill(id + 1, place, place + 32);
      else if (kind === CHECK_IDENTITY) {
        answer = Number(this.guest.memory.subarray(place, place + 32).every((byte) => byte === id + 1));
      } else if (kind === REFERENCES) references.push(detail);
      else throw new Error(`step ${kind}`);
    }
  }
  /** Bytes of the block's own stack ever used; it starts zeroed. */
  stackUsed() {
    const start = this.report + REPORT_BYTES;
    const stack = new Uint8Array(this.kmem.buffer, start, 8000);
    return stack.length - stack.findIndex((byte) => byte !== 0);
  }
}

for (const width of [4, 8]) {
  const kmem = kernelMemory(sigs);
  const kernel = new WebAssembly.Instance(kmod, stubImports(sigs, kmem)).exports;
  const pid = kernel.kernel_create_process();
  const guest = new Guest();
  const [one, two] = [101, 102].map((owner) => new Thread(kmem, guest, pid, owner, width));
  for (const thread of [one, two]) for (const id of [0, 7]) thread.addModule(id);
  one.store(0, 3, 30);
  one.store(7, 9, 90);

  one.run(SAVE_TABLES);
  const records = one.check(one.k.kernel_fork_core_take_records());
  let listed = 0;
  for (let first = records; two.k.kernel_fork_core_next_record(width, first) === 1n; first = 0n) listed++;
  expect(listed === 6, `${width * 8} bit: all records are listed (got ${listed})`);
  two.run(RESTORE_TABLES, records);
  expect(two.tables.get(0).get(3) === 30 && two.tables.get(7).get(9) === 90,
    `${width * 8} bit: a thread takes over another's tables`);
  expect(two.k.kernel_fork_core_changed_pages(7, 1) === 1n, `${width * 8} bit: and knows that they changed`);
  two.check(two.k.kernel_fork_core_release_records(width, records));
  expect(guest.mapped.size === 0, `${width * 8} bit: no memory of the program stays mapped`);

  // A large save must not make the kernel's memory grow, which never shrinks.
  const before = kmem.buffer.byteLength;
  for (let page = 0; page < 20000; page++) one.tables.get(0).set(page, page);
  one.check(one.k.kernel_fork_core_mark_table(0, 1, 0n, 20000n));
  one.run(SAVE_TABLES);
  const large = one.check(one.k.kernel_fork_core_take_records());
  two.run(RESTORE_TABLES, large);
  expect(two.tables.get(0).get(19999) === 19999, `${width * 8} bit: 20,000 pages arrive`);
  expect(kmem.buffer.byteLength === before, `${width * 8} bit: and the kernel's memory did not grow`);

  // Failures: no memory, another module, damage.
  guest.budget = 1;
  let errno;
  try { one.run(SAVE_TABLES); } catch (error) { errno = error.errno; }
  expect(errno === ENOMEM, `${width * 8} bit: a save without memory fails with ENOMEM (got ${errno})`);
  guest.budget = Infinity;
  expect(guest.mapped.has(Number(large)),
    `${width * 8} bit: and leaves the older records alone`);
  guest.memory[Number(large)] ^= 1;
  let why;
  try { two.run(RESTORE_TABLES, large); } catch (error) { why = error.message; }
  expect(typeof why === "string" && why.length > 10, `${width * 8} bit: damaged records are refused: ${why}`);
  guest.memory[Number(large)] ^= 1;
  two.check(two.k.kernel_fork_core_release_records(width, large));
  expect(guest.mapped.size === 0, `${width * 8} bit: nothing is left`);

  const used = Math.max(one.stackUsed(), two.stackUsed());
  expect(used < 4000, `${width * 8} bit: at most half of the block's stack is used (${used} bytes)`);
  expect(kernel.kernel_direct_lock_holder() === 0, `${width * 8} bit: no call kept the kernel lock`);
  expect(kernel.kernel_direct_release_owner(101) + kernel.kernel_direct_release_owner(102) === 2,
    `${width * 8} bit: both threads are released`);
}
process.exit(failures.length ? 1 : 0);
