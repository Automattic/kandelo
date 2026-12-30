/**
 * The SDK delegation service with a stand-in for the machine: this file plays
 * the guest's filesystem and its `cc`, so it needs the sysroot and the native
 * SDK but no guest compiler. sdk-tool-delegation.test.ts covers real guests.
 */
import { execFileSync } from "node:child_process";
import { existsSync, lstatSync, mkdtempSync, readFileSync, readlinkSync, readdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { HostTcpConnection } from "../src/networking/host-tcp-service";
import {
  SdkToolDelegationService,
  type SdkToolDecision,
  type SdkToolDelegationHost,
  type SdkToolDelegationOptions,
} from "../src/owner/sdk-tool-delegation";

const repoRoot = join(import.meta.dirname, "../..");
const driver = join(repoRoot, "sdk/.build/bin/kandelo-cc");

/** Frame types between the guest driver and the supervisor (delegate/mod.rs). */
const OPEN = 1, ACCEPT = 16, REFUSE = 17, STDERR = 19, EXIT = 20;

let clangVersion: string;
beforeAll(() => {
  execFileSync("bash", [join(repoRoot, "scripts/build-kandelo-cc.sh"), "--if-stale"], { stdio: "pipe" });
  // Asked as the service asks: a wrapped clang answers for its wrapper.
  const resources = execFileSync(driver, ["-print-resource-dir"], {
    encoding: "utf8",
    env: {
      ...process.env,
      WASM_POSIX_INVOKED_AS: "wasm32posix-cc",
      WASM_POSIX_SYSROOT: join(repoRoot, "sysroot"),
      WASM_POSIX_GLUE_DIR: join(repoRoot, "libc/glue"),
    },
  });
  clangVersion = basename(realpathSync(resources.trim()));
}, 600_000);

/** The part of the guest's filesystem the service reads. */
class FakeMachine implements SdkToolDelegationHost {
  accept!: (connection: HostTcpConnection) => void;
  reads = 0;
  closed = false;

  async serveHostTcp(address: string, port: number, accept: (connection: HostTcpConnection) => void) {
    this.accept = accept;
    return { address, port, closed: new Promise<string>(() => {}), close: () => { this.closed = true; } };
  }

  private hostPath(path: string): string | null {
    for (const [guest, host] of [
      ["/usr/lib/kandelo/wasm32posix/glue", "libc/glue"], ["/usr/include", "sysroot/include"], ["/usr/lib", "sysroot/lib"],
    ]) {
      if (path === guest || path.startsWith(`${guest}/`)) return join(repoRoot, host!, path.slice(guest!.length));
    }
    return null;
  }

  async readDirFromVfs(path: string) {
    const directory = (name: string) => ({ name, mode: 0o040755, size: 0 });
    const known: Record<string, object[]> = {
      "/": [directory("usr")],
      "/usr": [directory("bin")],
      "/usr/bin": [{ name: "cc", mode: 0o120777, size: 0, target: "clang" }, { name: "clang", mode: 0o100755, size: 1 }],
      "/usr/lib/llvm/lib/clang": [directory(clangVersion)],
    };
    const host = this.hostPath(path);
    return (known[path] ?? (host && readdirSync(host).map((name) => {
      const stat = lstatSync(join(host, name));
      const target = stat.isSymbolicLink() ? { target: readlinkSync(join(host, name)) } : {};
      return { name, mode: stat.mode, size: stat.size, ...target };
    }))) as Awaited<ReturnType<SdkToolDelegationHost["readDirFromVfs"]>>;
  }

  async readFileRangeFromVfs(path: string, offset: number, length: number) {
    this.reads++;
    return new Uint8Array(readFileSync(this.hostPath(path)!).subarray(offset, offset + length));
  }

  /** Run the guest's `cc`: everything it is sent, by frame type, and whether it was reset. */
  async cc(args: string[], options: { cwd?: string; leave?: boolean } = {}) {
    const fields = [
      ["version", "3"], ["name", "cc"], ["program", "/usr/bin/clang"], ["cwd", options.cwd ?? "/work"],
      ...args.map((arg) => ["arg", arg]),
    ].map(([key, value]) => `${key}=${value}\0`).join("");
    const open = Buffer.alloc(5 + fields.length);
    open[0] = OPEN;
    open.writeUInt32LE(fields.length, 1);
    open.write(fields, 5);
    const received: Buffer[] = [];
    let reset = false;
    const done = Promise.withResolvers<void>();
    this.accept({
      remote: { address: "192.0.2.2", port: 1 },
      peer: { pid: 42, uid: 0, gid: 0 },
      readable: new ReadableStream({
        start(controller) {
          controller.enqueue(new Uint8Array(open));
          if (options.leave) controller.close();
        },
      }),
      writable: new WritableStream({
        write(chunk) { received.push(Buffer.from(chunk)); },
        close() { done.resolve(); },
        abort() { done.resolve(); },
      }),
      abort() { reset = true; done.resolve(); },
    });
    await done.promise;
    const answer = new Map<number, Buffer>();
    for (let bytes = Buffer.concat(received); bytes.length > 0;) {
      const end = 5 + bytes.readUInt32LE(1);
      answer.set(bytes[0]!, Buffer.concat([answer.get(bytes[0]!) ?? Buffer.alloc(0), bytes.subarray(5, end)]));
      bytes = bytes.subarray(end);
    }
    return { answer, reset };
  }
}

describe("the SDK delegation service", () => {
  let work: string;
  let machine: FakeMachine;
  let decisions: SdkToolDecision[];
  let service: SdkToolDelegationService | undefined;

  beforeEach(() => {
    work = realpathSync(mkdtempSync(join(tmpdir(), "kandelo-sdk-service-test-")));
    machine = new FakeMachine();
    decisions = [];
    service = undefined;
  });
  afterEach(async () => {
    await service?.close();
    rmSync(work, { recursive: true, force: true });
  });

  async function start(options: Partial<SdkToolDelegationOptions> = {}): Promise<void> {
    service = await SdkToolDelegationService.start(
      machine, { driver, onDecision: (decision) => decisions.push(decision), ...options },
      [{ mountPoint: "/work", hostPath: work }],
    );
  }

  it("refuses a bad configuration before it listens", async () => {
    await expect(start({ driver: "kandelo-cc" })).rejects.toThrow(/absolute host path/);
    await expect(start({ driver: join(work, "none") })).rejects.toThrow(/ENOENT/);
    await expect(start({ driver: "/bin/echo" })).rejects.toThrow(/no delegation service/);
    await expect(start({ programs: [] })).rejects.toThrow(/empty/);
    await expect(start({ programs: ["/bin/sh"] })).rejects.toThrow(/does not name a delegable SDK tool/);
    await expect(start({ programs: ["usr/bin/cc"] })).rejects.toThrow(/absolute guest path/);
    expect(machine.accept).toBeUndefined();
  });

  it("compiles on the mount with one copy of the guest's SDK", async () => {
    writeFileSync(join(work, "a.c"), "#include <stdio.h>\nint main(void) { return puts(\"a\"); }\n");
    writeFileSync(join(work, "bad.c"), "int main(void) { return missing; }\n");
    await start();
    expect(machine.reads).toBe(0);
    const runs = await Promise.all([
      machine.cc(["a.c", "-o", "a.wasm"]), machine.cc(["-c", "a.c"]), machine.cc(["-c", "bad.c"]),
      machine.cc(["-c", "/etc/passwd"]),
    ]);
    const exits = runs.map(({ answer }) => answer.get(EXIT)?.readUInt32LE(1));
    expect(exits, decisions.map((d) => d.reason).join("\n")).toEqual([0, 0, 1, undefined]);
    expect(runs[0]!.answer.has(ACCEPT)).toBe(true);
    expect(runs[2]!.answer.get(STDERR)!.toString()).toContain("bad.c:1:");
    expect(runs[3]!.answer.get(REFUSE)!.toString()).toMatch(/not on a host-backed mount/);
    expect(WebAssembly.validate(readFileSync(join(work, "a.wasm")))).toBe(true);
    expect(existsSync(join(work, "a.o"))).toBe(true);
    // Reports travel apart from the answer to the guest.
    await vi.waitFor(() => expect(decisions).toHaveLength(4));
    expect(decisions.map((d) => d.pid)).toEqual([42, 42, 42, 42]);
    expect(decisions.filter((d) => d.delegated).map((d) => d.exit)).toContainEqual({ status: 1 });

    const reads = machine.reads;
    await machine.cc(["-c", "a.c"]);
    expect(machine.reads).toBe(reads);
  }, 120_000);

  it("runs tools in the guest when the SDK cannot be copied", async () => {
    machine.readFileRangeFromVfs = async () => null;
    writeFileSync(join(work, "a.c"), "int a;\n");
    await start();
    const { answer } = await machine.cc(["-c", "a.c"]);
    expect(answer.get(REFUSE)!.toString()).toMatch(/changed while it was copied/);
    await vi.waitFor(() => expect(decisions).toMatchObject([{ pid: 42, name: "cc", delegated: false }]));
  }, 60_000);

  it("kills a tool whose guest is gone, and everything when the machine is", async () => {
    // Reading a FIFO nobody writes, the compiler waits for ever.
    execFileSync("mkfifo", [join(work, "wait.c")]);
    await start();
    const directory = dirname(service!.socket);
    await machine.cc(["-c", "wait.c"], { leave: true });
    await vi.waitFor(() => expect(decisions).toMatchObject([{ delegated: true, exit: { signal: "KILL" } }]));

    const pending = machine.cc(["-c", "wait.c"]);
    const native = () => execFileSync("/bin/ps", ["-axo", "command="], { encoding: "utf8" }).includes(work);
    await vi.waitFor(() => expect(native()).toBe(true), 10_000);
    await service!.close();
    await pending;
    expect(native()).toBe(false);
    expect(existsSync(directory)).toBe(false);
    expect(machine.closed).toBe(true);
  }, 60_000);
});
