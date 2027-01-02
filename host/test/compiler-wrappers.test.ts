/**
 * kandelo-rustc-wrapper and kandelo-go-tool in a real guest, with this file in
 * place of the host's delegation service and its native compilers. sdk-delegation-service.test.ts
 * covers the service with this program's half played by the test.
 * WHY TypeScript: it drives the Node host's own API.
 */
import { execFileSync } from "node:child_process";
import { join } from "node:path";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import type { HostTcpConnection } from "../src/networking/host-tcp-service";
import { internals } from "../src/owner/internals";
import { tryResolveBinary } from "../src/shared/binary-resolver";
import { makeHostScratchTempRoot } from "./centralized-test-helper";
import { SharedLibraryComputer } from "./support/shared-library-computer";

const wrapper = tryResolveBinary("programs/kandelo-cc/kandelo-rustc-wrapper.wasm");
const driver = tryResolveBinary("programs/kandelo-cc/kandelo-cc.wasm");
const fixtures = join(__dirname, "fixtures/rustc-wrapper");

/** Frames (delegate/mod.rs) and messages (delegate/rustc.rs). */
const ANSWER = 6, ACCEPT = 16, REFUSE = 17, STDERR = 19, EXIT = 20, REQUEST = 21;
const RUN_MACRO = 1, REPLY = 2, CALL = 3, DONE = 4, FAILED = 5, RUN_PROGRAM = 6, ENDED = 7;

const number = (value: number) => { const b = Buffer.alloc(4); b.writeUInt32LE(value); return b; };
const packet = (kind: number, body: Uint8Array | string) => Buffer.concat([Buffer.from([kind]), number(Buffer.from(body).length), Buffer.from(body)]);
const text = (value: string) => Buffer.concat([number(Buffer.byteLength(value)), Buffer.from(value)]);
const runMacro = (library: string, index: number, input: string) =>
  packet(RUN_MACRO, Buffer.concat([text(library), text("test_macros"), number(index), Buffer.from([0]), Buffer.from(input)]));

/** Reads packets from a stream that cuts them anywhere. */
class Packets {
  private pending = Buffer.alloc(0);
  constructor(private readonly more: () => Promise<Uint8Array>) {}
  async next(): Promise<[number, Buffer]> {
    while (this.pending.length < 5 || this.pending.length < 5 + this.pending.readUInt32LE(1)) {
      this.pending = Buffer.concat([this.pending, await this.more()]);
    }
    const end = 5 + this.pending.readUInt32LE(1);
    const found: [number, Buffer] = [this.pending[0]!, this.pending.subarray(5, end)];
    this.pending = this.pending.subarray(end);
    return found;
  }
}

/** Answer the wrappers of `computer` as the host would. Returns a wait for the
 * last answer's end. */
async function serve(computer: SharedLibraryComputer, compile: (compiler: Compiler) => Promise<void>) {
  let compiled: Promise<void> | undefined;
  await internals(computer.host).serveHostTcp("192.0.2.1", 7024, (connection) => {
    // A failed expectation must not leave the wrapper waiting.
    compiled = compile(new Compiler(connection)).catch((error) => { connection.abort(); throw error; });
    compiled.catch(() => {});
  });
  return () => compiled;
}

/** The host's end of one wrapper's connection. */
class Compiler {
  private readonly writer;
  private readonly frames;
  private readonly messages;
  constructor(connection: HostTcpConnection) {
    this.writer = connection.writable.getWriter();
    const reader = connection.readable.getReader();
    const ended = () => { throw new Error("the wrapper closed its connection"); };
    this.frames = new Packets(async () => (await reader.read()).value ?? ended());
    this.messages = new Packets(async () => {
      const [kind, bytes] = await this.frames.next();
      expect(kind).toBe(ANSWER);
      return bytes;
    });
  }
  request = () => this.frames.next();
  frame = (kind: number, body: Uint8Array | string) => this.writer.write(new Uint8Array(packet(kind, body)));
  /** Send a message in two frames, neither of which holds all of it. */
  async send(message: Buffer) {
    await this.frame(REQUEST, message.subarray(0, 3));
    await this.frame(REQUEST, message.subarray(3));
  }
  async receive(): Promise<[number, string]> {
    const [kind, body] = await this.messages.next();
    return [kind, body.toString("latin1")];
  }
  async exit(status: number) {
    await this.frame(EXIT, Buffer.concat([Buffer.from([0]), number(status)]));
  }
}

describe.skipIf(wrapper === null)("kandelo-rustc-wrapper", () => {
  const out = makeHostScratchTempRoot("rustc-wrapper-");
  let computer: SharedLibraryComputer | undefined;
  beforeAll(() => {
    const cc = (...args: string[]) => execFileSync("wasm32-kandelo-cc", ["-O2", ...args], { stdio: "pipe" });
    cc("-fPIC", "-shared", join(fixtures, "macros.c"), "-o", join(out, "libmacros.linked"));
    // The link does this itself in the guest, where macro libraries are made.
    execFileSync(join(__dirname, "../../scripts/run-wasm-fork-instrument.sh"),
      ["--entry", "env.fork", join(out, "libmacros.linked"), "-o", join(out, "libmacros.so")], { stdio: "pipe" });
    cc(join(fixtures, "report.c"), "-o", join(out, "report.wasm"));
  }, 120_000);
  afterEach(() => computer?.destroy());

  async function boot(compile?: (compiler: Compiler) => Promise<void>) {
    computer = await SharedLibraryComputer.boot({
      "/usr/bin/kandelo-rustc-wrapper": wrapper!,
      "/opt/rust/bin/rustc": join(out, "report.wasm"),
      "/opt/tools/cc": join(out, "report.wasm"),
      "/work/libmacros.so": join(out, "libmacros.so"),
    }, { enableTcpNetwork: true });
    const compiled = compile && await serve(computer, compile);
    const run = await computer.run("/usr/bin/kandelo-rustc-wrapper",
      ["kandelo-rustc-wrapper", "rustc", "--crate-name", "a"], ["PATH=/opt/tools:/opt/rust/bin", "REMOVED=yes"]);
    await compiled?.();
    return run;
  }

  it("becomes the guest's rustc when the host does not run it", async () => {
    const guest = { exitCode: 3, stdout: "<rustc><--crate-name><a> ADDED=(null) REMOVED=yes\n", stderr: "a warning\n" };
    expect(await boot()).toEqual(guest);
    await computer!.destroy();
    expect(await boot(async (compiler) => {
      const [, request] = await compiler.request();
      const fields = request.toString().split("\0");
      expect(fields).toEqual(expect.arrayContaining([
        "name=kandelo-rustc-wrapper", "rustc=/opt/rust/bin/rustc", "arg=--crate-name", "env=REMOVED=yes",
      ]));
      expect(fields).not.toContain("arg=rustc");
      await compiler.frame(REFUSE, "no");
    })).toEqual(guest);
  }, 60_000);

  it("runs the native rustc's macros and linker in the guest", async () => {
    const run = await boot(async (compiler) => {
      await compiler.request();
      await compiler.frame(ACCEPT, "stdin=none\0");
      // A macro that asks the compiler, which needs another macro to answer.
      await compiler.send(runMacro("/work/libmacros.so", 0, "outer"));
      expect(await compiler.receive()).toEqual([CALL, "outer"]);
      await compiler.send(runMacro("/work/libmacros.so", 0, "inner"));
      expect(await compiler.receive()).toEqual([CALL, "inner"]);
      await compiler.send(packet(REPLY, "one"));
      expect(await compiler.receive()).toEqual([DONE, "[one]"]);
      await compiler.frame(STDERR, "native\n");
      await compiler.send(packet(REPLY, "two"));
      expect(await compiler.receive()).toEqual([DONE, "[two]"]);
      // More than a frame or a socket buffer holds.
      const long = "x".repeat(3_000_000);
      await compiler.send(runMacro("/work/libmacros.so", 1, long));
      const [kind, body] = await compiler.receive();
      expect([kind, body === long]).toEqual([DONE, true]);
      await compiler.send(runMacro("/work/none.so", 0, ""));
      expect(await compiler.receive()).toEqual([FAILED, expect.stringContaining("none.so")]);
      await compiler.send(runMacro("/work/libmacros.so", 2, ""));
      expect(await compiler.receive()).toEqual([FAILED, "test_macros has no macro 2"]);

      const items = (...parts: [string, string][]) => Buffer.concat(parts.map(([tag, value]) => packet(tag.charCodeAt(0), value)));
      await compiler.send(packet(RUN_PROGRAM, items(["p", "cc"], ["a", "-o"], ["a", "a b"], ["e", "ADDED=1=2"], ["r", "REMOVED"])));
      const printed = "<cc><-o><a b> ADDED=1=2 REMOVED=(null)\n";
      expect(await compiler.receive()).toEqual([ENDED,
        Buffer.concat([Buffer.from([0]), number(3), text(printed), Buffer.from("a warning\n")]).toString("latin1")]);
      await compiler.send(packet(RUN_PROGRAM, items(["p", "/none"])));
      const [, missing] = await compiler.receive();
      expect(Buffer.from(missing, "latin1").subarray(0, 5)).toEqual(Buffer.concat([Buffer.from([2]), number(2)]));
      await compiler.exit(7);
    });
    expect(run).toEqual({ exitCode: 7, stdout: "macro: outer\nmacro: inner\n", stderr: "native\n" });
    expect(computer!.diagnostics).toEqual([]);
  }, 60_000);
});

describe.skipIf(driver === null)("kandelo-go-tool", () => {
  const out = makeHostScratchTempRoot("go-tool-");
  const tool = "/go/pkg/tool/kandelo_wasm32/compile";
  let computer: SharedLibraryComputer | undefined;
  beforeAll(() => {
    execFileSync("wasm32-kandelo-cc", ["-O2", join(fixtures, "report.c"), "-o", join(out, "report.wasm")], { stdio: "pipe" });
  }, 120_000);
  afterEach(() => computer?.destroy());

  async function boot(compile?: (compiler: Compiler) => Promise<void>, args = [tool, "-o", "a b"]) {
    computer = await SharedLibraryComputer.boot({
      "/usr/bin/kandelo-go-tool": driver!, [tool]: join(out, "report.wasm"),
    }, { enableTcpNetwork: true });
    const compiled = compile && await serve(computer, compile);
    const run = await computer.run("/usr/bin/kandelo-go-tool", ["kandelo-go-tool", ...args], ["REMOVED=yes"]);
    await compiled?.();
    return run;
  }

  it("becomes the guest's tool when the host does not run it", async () => {
    const guest = { exitCode: 3, stdout: `<${tool}><-o><a b> ADDED=(null) REMOVED=yes\n`, stderr: "a warning\n" };
    expect(await boot()).toEqual(guest);
    await computer!.destroy();
    expect(await boot(async (compiler) => {
      const [, request] = await compiler.request();
      const fields = request.toString().split("\0");
      expect(fields.filter((field) => /^(name|arg)=/.test(field)))
        .toEqual(["name=kandelo-go-tool", `arg=${tool}`, "arg=-o", "arg=a b"]);
      expect(fields).toContain("env=REMOVED=yes");
      await compiler.frame(REFUSE, "no");
    })).toEqual(guest);
    await computer!.destroy();
    expect(await boot(undefined, ["/none"])).toMatchObject({ exitCode: 127, stdout: "", stderr: expect.stringContaining("/none") });
  }, 60_000);

  it("stands for the native tool", async () => {
    expect(await boot(async (compiler) => {
      await compiler.request();
      await compiler.frame(ACCEPT, "stdin=none\0");
      await compiler.frame(STDERR, "native\n");
      await compiler.exit(2);
    })).toEqual({ exitCode: 2, stdout: "", stderr: "native\n" });
  }, 60_000);
});
