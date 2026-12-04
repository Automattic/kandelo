import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, it } from "vitest";

/*
 * Static guard over the built libc glue (libc/glue/channel_syscall.c).
 *
 * WHY: between __do_syscall_impl's CH_PENDING publication and its CH_IDLE
 * reset, the kernel owns the task's channel. A guest store in that window
 * to a page that a grouped fork left copy-on-write must break the alias
 * through request 603, which travels on this same channel; the process
 * Worker refuses it ("Copy-on-write break requested while its channel is
 * busy"). The heap-safepoint bound store once sat there. So the window
 * must hold no store at all: the guest only reads the channel while the
 * kernel owns it. This checks the instructions the SDK actually links, so
 * a codegen change (for example a spill of a loop local to the shadow
 * stack) fails here instead of in a timing-dependent grouped fork.
 */

const root = join(import.meta.dirname, "../..");
const scratch = mkdtempSync(join(tmpdir(), "pending-window-"));
afterAll(() => rmSync(scratch, { recursive: true, force: true }));

const STORE = /^(?:[if](?:32|64)\.store(?:8|16|32)?|[if](?:32|64)\.atomic\.(?:store(?:8|16|32)?|rmw)|i(?:32|64)\.atomic\.rmw|memory\.(?:fill|copy|init)|v128\.store)/;

function disassembledFunction(arch: "wasm32" | "wasm64", name: string): string[] {
  const source = join(scratch, `${arch}.c`), program = join(scratch, `${arch}.wasm`);
  // The SDK keeps the name section only for fork callers, whose fork
  // instrumentation needs it; a grouped fork is also the case this guards.
  writeFileSync(source, "#include <unistd.h>\nint main(int argc, char **argv) {\n"
    + "  (void)argv; if (argc > 99) return fork() < 0;\n  return getpid() > 0 ? 0 : 1;\n}\n");
  execFileSync(join(root, `sdk/bin/${arch}posix-cc`), [source, "-O2", "-o", program], { cwd: root, stdio: "pipe" });
  const text = execFileSync("wasm-objdump", ["-d", program], { encoding: "utf8", maxBuffer: 64 << 20 });
  const lines = text.split("\n");
  const start = lines.findIndex(line => line.endsWith(` <${name}>:`));
  if (start < 0) throw Error(`${name} is not a named function in the linked ${arch} program`);
  const end = lines.findIndex((line, index) => index > start && /^[0-9a-f]+ func\[\d+\]/.test(line));
  // Keep only the instruction text after the byte column.
  return lines.slice(start + 1, end < 0 ? undefined : end)
    .map(line => line.split("|")[1]?.trim() ?? "").filter(Boolean);
}

describe("libc channel syscall PENDING window", () => {
  for (const arch of ["wasm32", "wasm64"] as const) {
    it(`holds no store between the CH_PENDING publication and the CH_IDLE reset (${arch})`, () => {
      const body = disassembledFunction(arch, "__do_syscall_impl");
      const statusStore = (value: number, from: number) => body.findIndex((op, index) =>
        index > from && op.startsWith("i32.atomic.store ") && body[index - 1] === `i32.const ${value}`);
      const pending = statusStore(1, 0);
      const idle = statusStore(0, pending);
      expect(pending, "CH_PENDING atomic store").toBeGreaterThan(0);
      expect(idle, "CH_IDLE atomic store").toBeGreaterThan(pending);
      const window = body.slice(pending + 1, idle);
      // Prove this is the completion wait, with its safepoint still inside.
      expect(window.some(op => op.startsWith("memory.atomic.wait32"))).toBe(true);
      expect(window.some(op => /^call \d+ <kernel_heap_safepoint>$/.test(op))).toBe(true);
      expect(window.filter(op => STORE.test(op))).toEqual([]);
      // A call to a defined function could store; only host imports may run.
      expect(window.filter(op => /^call(?:_indirect)? /.test(op)
        && !/^call \d+ <kernel_heap_safepoint>$/.test(op))).toEqual([]);
    }, 120_000);
  }
});
