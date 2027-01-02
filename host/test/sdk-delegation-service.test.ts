/**
 * The SDK delegation service with a stand-in for the computer: this file plays
 * the guest's filesystem, its `cc` and its rustc wrapper, so it needs the
 * sysroot and the native SDK but no guest compiler. sdk-tool-delegation.test.ts covers real guests.
 */
import { execFileSync } from "node:child_process";
import { existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readlinkSync, readdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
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
const OPEN = 1, ANSWER = 6, ACCEPT = 16, REFUSE = 17, STDERR = 19, EXIT = 20, REQUEST = 21;

function frame(kind: number, payload: Uint8Array): Buffer {
  const bytes = Buffer.alloc(5 + payload.length);
  bytes[0] = kind;
  bytes.writeUInt32LE(payload.length, 1);
  bytes.set(payload, 5);
  return bytes;
}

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
class FakeComputer implements SdkToolDelegationHost {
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
      "/usr/bin": [{ name: "cc", mode: 0o120777, size: 0, target: "clang" }, { name: "clang", mode: 0o100755, size: 1 },
        { name: "kandelo-rustc-wrapper", mode: 0o100755, size: 1 }, { name: "kandelo-go-tool", mode: 0o120777, size: 0, target: "clang" }],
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
  cc(args: string[], options: { cwd?: string; leave?: boolean } = {}) {
    return this.driver([
      ["name", "cc"], ["program", "/usr/bin/clang"], ["cwd", options.cwd ?? "/work"],
      ...args.map((arg) => ["arg", arg]),
    ], options);
  }

  /** Run a guest driver, which answers the native rustc's requests with `answer`. */
  async driver(request: string[][], options: { leave?: boolean; answer?: (request: Buffer) => Uint8Array } = {}) {
    const fields = [["version", "3"], ...request].map(([key, value]) => `${key}=${value}\0`).join("");
    const answer = new Map<number, Buffer>();
    let pending = Buffer.alloc(0);
    let reset = false;
    const done = Promise.withResolvers<void>();
    let guest!: ReadableStreamDefaultController<Uint8Array>;
    const readable = new ReadableStream<Uint8Array>({
      start(controller) {
        guest = controller;
        controller.enqueue(new Uint8Array(frame(OPEN, Buffer.from(fields))));
        if (options.leave) controller.close();
      },
    });
    this.accept({
      remote: { address: "192.0.2.2", port: 1 },
      peer: { pid: 42, uid: 0, gid: 0 },
      readable,
      writable: new WritableStream({
        write(chunk) {
          pending = Buffer.concat([pending, chunk]);
          while (pending.length >= 5 && pending.length >= 5 + pending.readUInt32LE(1)) {
            const end = 5 + pending.readUInt32LE(1);
            const [kind, payload] = [pending[0]!, pending.subarray(5, end)];
            answer.set(kind, Buffer.concat([answer.get(kind) ?? Buffer.alloc(0), payload]));
            if (kind === REQUEST) guest.enqueue(new Uint8Array(frame(ANSWER, options.answer!(payload))));
            pending = pending.subarray(end);
          }
        },
        close() { done.resolve(); },
        abort() { done.resolve(); },
      }),
      abort() { reset = true; done.resolve(); },
    });
    await done.promise;
    return { answer, reset };
  }
}

describe("the SDK delegation service", () => {
  let work: string;
  let computer: FakeComputer;
  let decisions: SdkToolDecision[];
  let service: SdkToolDelegationService | undefined;

  beforeEach(() => {
    work = realpathSync(mkdtempSync(join(tmpdir(), "kandelo-sdk-service-test-")));
    computer = new FakeComputer();
    decisions = [];
    service = undefined;
  });
  afterEach(async () => {
    await service?.close();
    rmSync(work, { recursive: true, force: true });
  });

  async function start(options: Partial<SdkToolDelegationOptions> = {}): Promise<void> {
    service = await SdkToolDelegationService.start(
      computer, { driver, onDecision: (decision) => decisions.push(decision), ...options },
      [{ mountPoint: "/work", hostPath: work }, { mountPoint: work, hostPath: work }],
    );
  }

  it("refuses a bad configuration before it listens", async () => {
    await expect(start({ driver: "kandelo-cc" })).rejects.toThrow(/absolute host path/);
    await expect(start({ driver: join(work, "none") })).rejects.toThrow(/ENOENT/);
    await expect(start({ driver: "/bin/echo" })).rejects.toThrow(/no delegation service/);
    await expect(start({ programs: [] })).rejects.toThrow(/empty/);
    await expect(start({ programs: ["/bin/sh"] })).rejects.toThrow(/does not name a delegable SDK tool/);
    await expect(start({ programs: ["usr/bin/cc"] })).rejects.toThrow(/absolute guest path/);
    expect(computer.accept).toBeUndefined();
  });

  it("compiles on the mount with one copy of the guest's SDK", async () => {
    writeFileSync(join(work, "a.c"), "#include <stdio.h>\nint main(void) { return puts(\"a\"); }\n");
    writeFileSync(join(work, "bad.c"), "int main(void) { return missing; }\n");
    await start();
    expect(computer.reads).toBe(0);
    const runs = await Promise.all([
      computer.cc(["a.c", "-o", "a.wasm"]), computer.cc(["-c", "a.c"]), computer.cc(["-c", "bad.c"]),
      computer.cc(["-c", "/etc/passwd"]),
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

    const reads = computer.reads;
    await computer.cc(["-c", "a.c"]);
    expect(computer.reads).toBe(reads);
  }, 120_000);

  it("runs tools in the guest when the SDK cannot be copied", async () => {
    computer.readFileRangeFromVfs = async () => null;
    writeFileSync(join(work, "a.c"), "int a;\n");
    await start();
    const { answer } = await computer.cc(["-c", "a.c"]);
    expect(answer.get(REFUSE)!.toString()).toMatch(/changed while it was copied/);
    await vi.waitFor(() => expect(decisions).toMatchObject([{ pid: 42, name: "cc", delegated: false }]));
  }, 60_000);

  it("runs a rustc of the guest's release natively, and its requests in the guest", async () => {
    // A rustc that asks its guest one thing, then writes what it was told
    // and how it was run.
    const release = "rustc 9.9.9 (test)";
    const [native, guest] = [join(work, "native"), join(work, "guest")];
    const libraries = join(guest, "lib/rustlib/wasm32-unknown-kandelo/lib");
    for (const directory of [join(native, "bin"), join(guest, "bin"), libraries]) mkdirSync(directory, { recursive: true });
    writeFileSync(join(native, "bin/rustc"), `#!${process.execPath}
      const fs = require("node:fs"), args = process.argv.slice(2), fd = +process.env.KANDELO_RUSTC_GUEST_FD;
      if (args[0] === "--version") { console.log(${JSON.stringify(release)}); process.exit(); }
      fs.writeSync(fd, "question");
      const answer = Buffer.alloc(6);
      for (let n = 0; n < 6;) n += fs.readSync(fd, answer, n, 6 - n);
      fs.writeFileSync("out", JSON.stringify({ args, answer: String(answer), cwd: process.cwd(), crate: process.env.CRATE }));
      console.error("warning: " + __dirname);
    `, { mode: 0o755 });
    const metadata = `rust\0\0\0\x0a${release}`;
    const core = (text: string) => writeFileSync(join(libraries, "libcore-1.rlib"),
      `!<arch>\n${"lib.rmeta/".padEnd(48)}${String(text.length).padEnd(10)}\`\n${text}`);
    core(metadata);
    writeFileSync(join(work, "lib.rs"), "");
    const rustc = (cwd: string, args: string[], answer?: (request: Buffer) => Uint8Array) => computer.driver([
      ["name", "kandelo-rustc-wrapper"], ["program", "/usr/bin/kandelo-rustc-wrapper"], ["cwd", cwd],
      ["rustc", join(guest, "bin/rustc")], ["env", "CRATE=a"], ["env", `TMPDIR=${work}`], ["env", "LD_PRELOAD=/x.so"],
      ...args.map((arg) => ["arg", arg]),
    ], { answer });

    await start({ env: { ...process.env, WASM_POSIX_GUEST_RUSTC: join(native, "bin/rustc") } });
    const asked: string[] = [];
    const run = await rustc(work, ["lib.rs", "--crate-type", "lib"], (request) => {
      asked.push(request.toString());
      return Buffer.from("answer");
    });
    expect(run.answer.get(REFUSE)?.toString()).toBeUndefined();
    expect(run.answer.get(STDERR)!.toString()).toBe(`warning: ${join(native, "bin")}\n`);
    expect(run.answer.get(EXIT)!.readUInt32LE(1)).toBe(0);
    expect(asked).toEqual(["question"]);
    expect(JSON.parse(readFileSync(join(work, "out"), "utf8"))).toEqual({
      args: ["lib.rs", "--crate-type", "lib", "--sysroot", guest], answer: "answer", cwd: work, crate: "a",
    });

    // What must run in the guest: a directory with another name here, a
    // question about the compiler, and another release.
    const refusal = async (cwd: string, args: string[]) => (await rustc(cwd, args)).answer.get(REFUSE)!.toString();
    expect(await refusal("/work", ["lib.rs"])).toMatch(/the compiler records the paths it uses/);
    expect(await refusal(work, ["-vV"])).toMatch(/-vV is not delegated/);
    core(metadata.replace("9.9.9", "9.9.8"));
    expect(await refusal(work, ["lib.rs"])).toMatch(/not the build machine's rustc 9\.9\.9/);
  }, 60_000);

  it("runs a compiler in the guest when the build machine has none for it", async () => {
    await start();
    const request = [["name", "kandelo-rustc-wrapper"], ["program", "/usr/bin/kandelo-rustc-wrapper"], ["cwd", "/work"]];
    expect((await computer.driver(request)).answer.get(REFUSE)!.toString()).toMatch(/no rustc for guests/);
    const go = [["name", "kandelo-go-tool"], ["program", "/usr/bin/clang"], ["cwd", "/work"]];
    expect((await computer.driver(go)).answer.get(REFUSE)!.toString()).toMatch(/no Go tools for guests/);
    await service!.close();
    await start({ env: { ...process.env, WASM_POSIX_GUEST_RUSTC: join(work, "none") } });
    expect((await computer.driver(request)).answer.get(REFUSE)!.toString()).toMatch(/cannot run WASM_POSIX_GUEST_RUSTC/);
  }, 60_000);

  it("runs the Go tools of the guest's release natively", async () => {
    const [native, guest] = [join(work, "native"), join(work, "guest")];
    for (const directory of [native, guest]) mkdirSync(directory);
    for (const tool of ["compile", "link"]) writeFileSync(join(native, tool), `#!${process.execPath}
      const args = process.argv.slice(2);
      if (args[0] === "-V=full") { console.log("compile version go9.9 buildID=a/b"); process.exit(); }
      require("node:fs").writeFileSync("out", JSON.stringify({ tool: "${tool}", args, cwd: process.cwd(), goos: process.env.GOOS }));
      console.error("note: " + __dirname);
      process.exitCode = 2;
    `, { mode: 0o755 });
    writeFileSync(join(guest, "VERSION"), "go9.9\ntime 2027-01-01T00:00:00Z\n");
    for (const file of ["a.go", "a.a"]) writeFileSync(join(work, file), "");
    const go = async (tool: string, args: string[], cwd = work) => (await computer.driver([
      ["name", "kandelo-go-tool"], ["program", "/usr/bin/clang"], ["cwd", cwd], ["env", "GOOS=kandelo"], ["env", "GOARCH=wasm32"],
      ...[join(guest, "pkg/tool/kandelo_wasm32", tool), ...args].map((arg) => ["arg", arg]),
    ])).answer;
    await start({ env: { ...process.env, WASM_POSIX_GUEST_GO_TOOLS: native } });
    for (const [tool, args] of [["compile", ["-o", "a.o", "a.go"]], ["link", ["-o", "a.out", "a.a"]]] as const) {
      const answer = await go(tool, [...args]);
      expect(answer.get(REFUSE)?.toString()).toBeUndefined();
      expect(answer.get(STDERR)!.toString()).toBe(`note: ${native}\n`);
      expect(answer.get(EXIT)!.readUInt32LE(1)).toBe(2);
      expect(JSON.parse(readFileSync(join(work, "out"), "utf8"))).toEqual({ tool, args, cwd: work, goos: "kandelo" });
    }

    const refusal = async (...command: Parameters<typeof go>) => (await go(...command)).get(REFUSE)!.toString();
    expect(await refusal("compile", ["a.go"], "/work")).toMatch(/the compiler records the paths it uses/);
    expect(await refusal("compile", ["-V=full"])).toMatch(/-V=full is not delegated/);
    expect(await refusal("vet", ["a.go"])).toMatch(/not a Go compiler, assembler or linker/);
    writeFileSync(join(guest, "VERSION"), "go9.8\n");
    expect(await refusal("compile", ["a.go"])).toMatch(/go9\.8, not the build machine's go9\.9/);
  }, 60_000);

  it("kills a tool whose guest is gone, and everything when the computer is", async () => {
    // Reading a FIFO nobody writes, the compiler waits for ever.
    execFileSync("mkfifo", [join(work, "wait.c")]);
    await start();
    const directory = dirname(service!.socket);
    await computer.cc(["-c", "wait.c"], { leave: true });
    await vi.waitFor(() => expect(decisions).toMatchObject([{ delegated: true, exit: { signal: "KILL" } }]));

    const pending = computer.cc(["-c", "wait.c"]);
    const native = () => execFileSync("/bin/ps", ["-axo", "command="], { encoding: "utf8" }).includes(work);
    await vi.waitFor(() => expect(native()).toBe(true), 10_000);
    await service!.close();
    await pending;
    expect(native()).toBe(false);
    expect(existsSync(directory)).toBe(false);
    expect(computer.closed).toBe(true);
  }, 60_000);
});
